//! The HBP client against a scripted TLS node that lies, stalls, drips or redirects (every
//! platform), and against the real node (`hollow_blobd`, in process, over TLS; module
//! `real`, Unix only like the node).

use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};

use ed25519_dalek::SigningKey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls;

use super::*;
use crate::node::blob::SealedBlob;
use crate::node::node_offer::tests::Ident;
use crate::test_tmp::{tempdir, TestDir};

// ── fixtures ────────────────────────────────────────────────────────────────

/// Mark `t` as answering for another key (the fill tests).
pub(crate) fn mark_key_changed_for_test(t: &NodeTarget) {
    super::mark_key_changed(t);
}

const PUBLIC: &str = "93.184.216.34";
const LOOP: &str = "127.0.0.1";

pub(crate) struct TlsMat {
    // The real node's TLS files (module `real`).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) cert: std::path::PathBuf,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) key: std::path::PathBuf,
    pem: Vec<u8>,
    server: Arc<rustls::ServerConfig>,
    _dir: TestDir,
}

pub(crate) fn tls() -> TlsMat {
    let names = ["localhost", "own.test", "friend.test", "lan.test", "mixed.test", "nas.local", "127.0.0.1"];
    let ck = rcgen::generate_simple_self_signed(names.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
    let dir = tempdir().unwrap();
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    std::fs::write(&cert, ck.cert.pem()).unwrap();
    std::fs::write(&key, ck.signing_key.serialize_pem()).unwrap();
    let der = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der()));
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![ck.cert.der().clone()], der)
        .unwrap();
    TlsMat { cert, key, pem: ck.cert.pem().into_bytes(), server: Arc::new(server), _dir: dir }
}

#[derive(Default)]
pub(crate) struct MapLookup(Mutex<HashMap<String, Vec<IpAddr>>>);

impl MapLookup {
    pub(crate) fn set(&self, host: &str, ips: &[&str]) {
        self.0.lock().unwrap().insert(host.into(), ips.iter().map(|i| i.parse().unwrap()).collect());
    }

    pub(crate) fn get(&self, host: &str) -> Vec<IpAddr> {
        self.0.lock().unwrap().get(host).cloned().unwrap_or_default()
    }

    pub(crate) fn set_ips(&self, host: &str, ips: Vec<IpAddr>) {
        self.0.lock().unwrap().insert(host.into(), ips);
    }
}

impl Lookup for MapLookup {
    fn lookup<'a>(&'a self, host: &'a str) -> LookupFuture<'a> {
        let r = self.0.lock().unwrap().get(host).cloned();
        Box::pin(async move { r.ok_or_else(|| std::io::Error::new(ErrorKind::NotFound, "no such name")) })
    }
}


pub(crate) fn quick() -> Timeouts {
    Timeouts {
        connect: Duration::from_secs(1),
        small: Duration::from_secs(2),
        idle: Duration::from_secs(1),
        bulk_base: Duration::from_secs(3),
        bulk_floor_bps: 64 * 1024,
    }
}

/// A client that trusts the test certificate; `friend.test` and every address in
/// `remap` judged first, then dialled on loopback.
pub(crate) fn client(t: &TlsMat, lookup: &Arc<MapLookup>, timeouts: Timeouts) -> HbpClient {
    lookup.set("own.test", &[LOOP]);
    lookup.set("friend.test", &[PUBLIC]);
    let remap = [(PUBLIC, LOOP), ("10.0.0.9", LOOP), ("192.168.1.4", LOOP)];
    let remap = remap.iter().map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap())).collect();
    HbpClient::for_test(lookup.clone(), timeouts, TestHooks { root_pem: t.pem.clone(), remap })
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}


fn writer(me: &Ident, dev: usize) -> Writer {
    Writer { device: me.d[dev].clone(), master: me.master(), roster_digest: Some(me.roster().digest()) }
}

pub(crate) struct Sealed {
    pub(crate) plain: Vec<u8>,
    pub(crate) ct: Arc<Vec<u8>>,
    pub(crate) index: BlobIndex,
    pub(crate) m: BlobMaterial,
}

fn seal(size: u64, seed: u8) -> Sealed {
    let plain: Vec<u8> = (0..size).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ ((i >> 11) as u8)).collect();
    let mut ct = Vec::new();
    let sealed = blob::encrypt(&plain[..], size, |_, c| {
        ct.extend_from_slice(c);
        Ok(())
    })
    .unwrap();
    let SealedBlob { id, index, key, prefix, size, .. } = sealed;
    Sealed { plain, ct: Arc::new(ct), index, m: BlobMaterial { id, key, prefix, size } }
}

fn src(s: &Sealed) -> Arc<dyn CipherSource> {
    Arc::new(Vec::clone(&s.ct))
}

async fn read_all(c: &HbpClient, sources: &[NodeTarget], m: &BlobMaterial) -> (Result<[u8; 32], ReadFailure>, Vec<u8>) {
    let mut got = Vec::new();
    let mut sink = |b: &[u8]| {
        got.extend_from_slice(b);
        Ok(())
    };
    let r = c.read_all(sources, m, &mut sink).await;
    (r, got)
}

async fn read_range(c: &HbpClient, sources: &[NodeTarget], m: &BlobMaterial, a: u64, b: u64) -> (Result<(), ReadFailure>, Vec<u8>) {
    let mut got = Vec::new();
    let mut sink = |x: &[u8]| {
        got.extend_from_slice(x);
        Ok(())
    };
    let r = c.read_range(sources, m, a, b, &mut sink).await;
    (r, got)
}

fn sha(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

// ── a scripted node ─────────────────────────────────────────────────────────

pub(crate) enum Raw {
    Answer(Vec<u8>),
    /// Headers and the first part of a body, then nothing for a minute.
    Stall(Vec<u8>),
    /// Headers at once, then the body one byte every 200 ms.
    Drip(Vec<u8>, Vec<u8>),
}

pub(crate) type Handler = Arc<dyn Fn(&str) -> Raw + Send + Sync>;

pub(crate) struct RawServer {
    pub(crate) port: u16,
    pub(crate) accepts: Arc<AtomicUsize>,
    pub(crate) requests: Arc<Mutex<Vec<String>>>,
}

pub(crate) fn http(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

/// A TLS server answering every request through `handler`; `None` = accept TCP and
/// never speak (not even TLS).
pub(crate) async fn raw_server(t: &TlsMat, handler: Option<Handler>) -> RawServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let acceptor = tokio_rustls::TlsAcceptor::from(t.server.clone());
    let (a2, r2) = (accepts.clone(), requests.clone());
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else { return };
            a2.fetch_add(1, Ordering::SeqCst);
            let (acceptor, handler, requests) = (acceptor.clone(), handler.clone(), r2.clone());
            tokio::spawn(async move {
                let Some(handler) = handler else {
                    let _keep = tcp;
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    return;
                };
                let Ok(mut s) = acceptor.accept(tcp).await else { return };
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
                    match s.read(&mut b).await {
                        Ok(1) => head.push(b[0]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_string();
                requests.lock().unwrap().push(head.lines().next().unwrap_or_default().to_string());
                // The request body is read off before answering, as a node does.
                let declared = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                    .unwrap_or(0);
                let mut left = declared;
                let mut buf = vec![0u8; 64 * 1024];
                while left > 0 {
                    match s.read(&mut buf[..left.min(64 * 1024)]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => left -= n,
                    }
                }
                match handler(&head) {
                    Raw::Answer(bytes) => {
                        let _ = s.write_all(&bytes).await;
                        let _ = s.shutdown().await;
                    }
                    Raw::Drip(head, body) => {
                        let _ = s.write_all(&head).await;
                        let _ = s.flush().await;
                        for b in body {
                            if s.write_all(&[b]).await.is_err() || s.flush().await.is_err() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                    }
                    Raw::Stall(bytes) => {
                        let _ = s.write_all(&bytes).await;
                        let _ = s.flush().await;
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                }
            });
        }
    });
    RawServer { port, accepts, requests }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Evil {
    /// Serves the blob as it is.
    Honest,
    BadSig,
    KeySwap,
    BigStatus,
    BigIndex,
    LongBody,
    IgnoreRange,
    WrongRange,
    StallBody,
    /// A range read answered by nothing at all, not even a head.
    StallHead,
    Tamper(u32),
    /// A range body with no length, closed by the connection, five bytes too long.
    Unframed,
    /// A status body past the bound with no length.
    BigStatusUnframed,
    /// A status that declares a body past the bound, sends a few bytes, then stalls.
    BigStatusDeclared,
}

/// A response framed only by the connection closing.
fn unframed(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

/// A node that serves one blob and lies the way `mode` says; everything else honest.
pub(crate) fn evil(key: SigningKey, s: &Sealed, mode: Evil) -> Handler {
    let other = SigningKey::from_bytes(&[0x5a; 32]);
    let (index, mut ct, id) = (s.index.as_bytes().to_vec(), Vec::clone(&s.ct), s.m.id.hex());
    if let Evil::Tamper(chunk) = mode {
        ct[(u64::from(chunk) * CHUNK_CIPHER + 7) as usize] ^= 1;
    }
    Arc::new(move |head: &str| {
        let line = head.lines().next().unwrap_or_default();
        let target = line.split(' ').nth(1).unwrap_or_default();
        if let Some(q) = target.strip_prefix("/status?c=") {
            let c = hex::decode(q).unwrap_or_default();
            let signer = if matches!(mode, Evil::KeySwap | Evil::BadSig) { &other } else { &key };
            let named = if mode == Evil::KeySwap { &other } else { &key };
            let mut body = serde_json::json!({ "v": 1, "node": hex::encode(named.verifying_key().to_bytes()), "accepting": true }).to_string();
            if matches!(mode, Evil::BigStatus | Evil::BigStatusUnframed) {
                body = format!("{{\"v\":1,\"pad\":\"{}\"}}", "x".repeat(100 * 1024));
            }
            let now = now_s() as i64;
            let sig = hbp_auth::sign_status(signer, &c, now, body.as_bytes());
            let h = [("Hbp-Time", now.to_string()), ("Hbp-Sig", hex::encode(sig))];
            if mode == Evil::BigStatusDeclared {
                return Raw::Stall(unframed("200 OK", &[("Content-Length", (100 * 1024).to_string())], b"{\"v\":1"));
            }
            if mode == Evil::BigStatusUnframed {
                return Raw::Answer(unframed("200 OK", &h, body.as_bytes()));
            }
            return Raw::Answer(http("200 OK", &h, body.as_bytes()));
        }
        if target == format!("/b/{id}.idx") {
            let mut idx = index.clone();
            if mode == Evil::BigIndex {
                idx.extend_from_slice(&[0u8; 4096]);
            }
            return Raw::Answer(http("200 OK", &[], &idx));
        }
        if target == format!("/b/{id}") {
            let range = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string))
                .and_then(|r| r.split_once('-').map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())));
            let Some((a, b)) = range else { return Raw::Answer(http("200 OK", &[], &ct)) };
            let total = ct.len();
            let slice = &ct[a..=b];
            let cr = |a: usize, b: usize| ("Content-Range", format!("bytes {a}-{b}/{total}"));
            return match mode {
                Evil::LongBody => {
                    let mut body = slice.to_vec();
                    body.extend_from_slice(&[0u8; 5]);
                    Raw::Answer(http("206 Partial Content", &[cr(a, b)], &body))
                }
                Evil::IgnoreRange => Raw::Answer(http("200 OK", &[], &ct)),
                Evil::StallHead => Raw::Stall(Vec::new()),
                // The right bytes, but a total no blob of this geometry has.
                Evil::WrongRange => Raw::Answer(http("206 Partial Content", &[("Content-Range", format!("bytes {a}-{b}/{}", total + 1))], slice)),
                Evil::Unframed => {
                    let mut body = slice.to_vec();
                    body.extend_from_slice(&[0u8; 5]);
                    Raw::Answer(unframed("206 Partial Content", &[cr(a, b)], &body))
                }
                Evil::StallBody => {
                    let mut out = http("206 Partial Content", &[cr(a, b)], &slice[..slice.len() / 3]);
                    // The declared length is the whole slice; only a third of it comes.
                    let declared = format!("Content-Length: {}", slice.len() / 3);
                    let whole = format!("Content-Length: {}", slice.len());
                    let text = String::from_utf8_lossy(&out[..out.len() - slice.len() / 3]).replace(&declared, &whole);
                    let mut head = text.into_bytes();
                    head.extend_from_slice(&slice[..slice.len() / 3]);
                    out = head;
                    Raw::Stall(out)
                }
                _ => Raw::Answer(http("206 Partial Content", &[cr(a, b)], slice)),
            };
        }
        Raw::Answer(http("404 Not Found", &[], br#"{"error":"not_found"}"#))
    })
}

fn evil_target(key: &SigningKey, port: u16) -> NodeTarget {
    NodeTarget {
        addr: NodeAddr { key: hex::encode(key.verifying_key().to_bytes()), endpoint: format!("https://own.test:{port}/") },
        own: true,
    }
}

/// A scripted node that serves `s` honestly: the good source the tests fall over to.
async fn honest(t: &TlsMat, s: &Sealed) -> (RawServer, NodeTarget) {
    let key = SigningKey::from_bytes(&[0x31; 32]);
    let raw = raw_server(t, Some(evil(key.clone(), s, Evil::Honest))).await;
    let target = evil_target(&key, raw.port);
    (raw, target)
}

// ── tests (every platform) ──────────────────────────────────────────────────

/// Each way a node can answer wrongly fails that source alone; the next one serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s4_lying_and_oversize_answers_fail_over() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let s = seal(2 * CHUNK_PLAIN + 7, 4);
    let (_good, tg) = honest(&t, &s).await;
    let cases = [
        (Evil::Tamper(2), HbpError::WrongBytes(BlobError::ChunkHash)),
        (Evil::BigIndex, HbpError::WrongBytes(BlobError::BadIndexLen)),
        (Evil::LongBody, HbpError::WrongBytes(BlobError::BadCipherLen)),
        (Evil::WrongRange, HbpError::WrongBytes(BlobError::BadCipherLen)),
        (Evil::IgnoreRange, HbpError::BadAnswer("range ignored")),
        (Evil::BigStatus, HbpError::BadAnswer("too large")),
        (Evil::BigStatusUnframed, HbpError::BadAnswer("too large")),
        // Refused on the declared length, before waiting on a body that never comes.
        (Evil::BigStatusDeclared, HbpError::BadAnswer("too large")),
        (Evil::BadSig, HbpError::BadStatus),
        (Evil::KeySwap, HbpError::KeyChanged),
    ];
    // From the middle of chunk 1, so a node ignoring Range cannot pass as honest.
    let (lo, hi) = ((CHUNK_PLAIN + 10) as usize, (2 * CHUNK_PLAIN + 5) as usize);
    // A body with no length that runs past the range: every chunk asked verified, the rest
    // goes unread with the connection.
    let key = SigningKey::from_bytes(&[0x32; 32]);
    let raw = raw_server(&t, Some(evil(key.clone(), &s, Evil::Unframed))).await;
    let (r, got) = read_range(&c, &[evil_target(&key, raw.port)], &s.m, lo as u64, hi as u64).await;
    assert_eq!(r, Ok(()));
    assert!(got == s.plain[lo..hi]);
    for (mode, want) in cases {
        let key = SigningKey::from_bytes(&[0x33; 32]);
        let raw = raw_server(&t, Some(evil(key.clone(), &s, mode))).await;
        let te = evil_target(&key, raw.port);
        let (r, got) = read_range(&c, &[te.clone(), tg.clone()], &s.m, lo as u64, hi as u64).await;
        assert_eq!(r, Ok(()), "the good node serves after {want:?}");
        assert!(got == s.plain[lo..hi]);
        let (r, got) = read_range(&c, &[te], &s.m, lo as u64, hi as u64).await;
        let fail = r.unwrap_err();
        assert_eq!(fail.tried, vec![want.clone()]);
        if mode == Evil::Tamper(2) {
            assert!(got == s.plain[lo..2 * CHUNK_PLAIN as usize], "chunk 1 only");
            assert_eq!(fail.delivered, CHUNK_PLAIN - 10);
        } else {
            assert!(got.is_empty(), "{want:?}: nothing handed up");
        }
        if matches!(mode, Evil::BadSig | Evil::KeySwap | Evil::BigStatus | Evil::BigStatusDeclared) {
            assert!(raw.requests.lock().unwrap().iter().all(|r| !r.contains("/b/")), "no blob asked of a node not proven");
        }
    }
}

/// A node that stops talking mid-body, or never finishes TLS, ends within the limits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s4_a_stalled_node_times_out_and_the_read_moves_on() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let s = seal(2 * CHUNK_PLAIN, 5);
    let (_good, tg) = honest(&t, &s).await;

    let key = SigningKey::from_bytes(&[0x34; 32]);
    // Mid-body: cut at the idle limit (1 s). No head: cut at the head limit (2 s), not
    // at the read's bulk limit (about 35 s).
    for mode in [Evil::StallBody, Evil::StallHead] {
        let raw = raw_server(&t, Some(evil(key.clone(), &s, mode))).await;
        let started = Instant::now();
        let (r, got) = read_all(&c, &[evil_target(&key, raw.port), tg.clone()], &s.m).await;
        assert_eq!(r, Ok(sha(&s.plain)));
        assert!(got == s.plain);
        assert!(started.elapsed() < Duration::from_secs(10), "the stall was cut ({:?})", started.elapsed());
        let (r, _) = read_all(&c, &[evil_target(&key, raw.port)], &s.m).await;
        assert_eq!(r.unwrap_err().tried, vec![HbpError::Unreachable("timeout")]);
    }

    let silent = raw_server(&t, None).await;
    let started = Instant::now();
    let e = c.status(&evil_target(&key, silent.port)).await.unwrap_err();
    assert!(matches!(e, HbpError::Unreachable(_)), "{e:?}");
    assert!(started.elapsed() < Duration::from_secs(8), "TLS that never comes is cut ({:?})", started.elapsed());
    assert_eq!(silent.accepts.load(Ordering::SeqCst), 1);
}

/// A redirect is refused, never followed, for reads and for the pusher's requests alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s4_a_redirect_is_refused_never_followed() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let elsewhere = raw_server(&t, None).await;
    let loc = format!("https://own.test:{}/status", elsewhere.port);
    let raw = raw_server(&t, Some(Arc::new(move |_| Raw::Answer(http("302 Found", &[("Location", loc.clone())], b""))))).await;
    let key = SigningKey::from_bytes(&[0x35; 32]);
    let target = evil_target(&key, raw.port);
    assert_eq!(c.status(&target).await.unwrap_err(), HbpError::Refused("redirect"));
    let s = seal(10, 6);
    let (r, _) = read_all(&c, std::slice::from_ref(&target), &s.m).await;
    assert_eq!(r.unwrap_err().tried, vec![HbpError::Refused("redirect")]);
    let e = storage_nodes::fresh_status(&c, &target.addr, true).await.unwrap_err();
    assert!(e.contains("redirect") && !e.contains("own.test") && !e.contains(&raw.port.to_string()), "{e}");
    assert_eq!(elsewhere.accepts.load(Ordering::SeqCst), 0, "the redirect target was never contacted");
}

/// Q7: a friend's node is reached only at public addresses. A name that resolves into
/// a private network (all of it or part), a private literal, a local name: refused
/// before any connection. Our own node at the same name is exempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s4_a_friend_node_on_a_private_address_is_never_contacted() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let listener = raw_server(&t, None).await;
    lookup.set("lan.test", &["10.0.0.9"]);
    lookup.set("mixed.test", &[PUBLIC, "192.168.1.4"]);
    let key = hex::encode([7u8; 32]);
    let at = |endpoint: String, own: bool| NodeTarget { addr: NodeAddr { key: key.clone(), endpoint }, own };
    let p = listener.port;
    // A name that resolves into a home network says so (S9 BUG B); an endpoint no friend's
    // offer could name stays a plain refusal.
    for (endpoint, why) in [
        (format!("https://lan.test:{p}/"), HOME),
        (format!("https://mixed.test:{p}/"), HOME),
        (format!("https://127.0.0.1:{p}/"), "address"),
        (format!("https://nas.local:{p}/"), "address"),
    ] {
        let e = c.status(&at(endpoint.clone(), false)).await.unwrap_err();
        assert_eq!(e, HbpError::Refused(why), "{endpoint}");
        let s = seal(10, 7);
        let (r, _) = read_all(&c, &[at(endpoint.clone(), false)], &s.m).await;
        assert_eq!(r.unwrap_err().tried, vec![HbpError::Refused(why)], "{endpoint}");
        assert_eq!(resolves_home(&endpoint), (why == HOME).then_some(true), "{endpoint}");
    }
    assert_eq!(listener.accepts.load(Ordering::SeqCst), 0, "no connection was made for a friend");
    let e = c.status(&at(format!("https://lan.test:{p}/"), true)).await.unwrap_err();
    assert!(matches!(e, HbpError::Unreachable(_)), "{e:?}");
    assert_eq!(listener.accepts.load(Ordering::SeqCst), 1, "our own node at a home address is dialled");
}

/// A node that answers at once and then drips its body (each read well inside the idle
/// limit) and never completes one chunk is left at that chunk once it falls below the
/// rate floor, long before the size-scaled bulk limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s4r_a_dripping_node_is_left_at_the_rate_floor() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let to = Timeouts { connect: Duration::from_secs(1), small: Duration::from_secs(2), idle: Duration::from_secs(1), bulk_base: Duration::from_secs(2), bulk_floor_bps: 64 * 1024 };
    let c = client(&t, &lookup, to);
    let s = seal(6 * CHUNK_PLAIN, 51);
    let (_good, tg) = honest(&t, &s).await;
    let key = SigningKey::from_bytes(&[0x36; 32]);
    let base = evil(key.clone(), &s, Evil::LongBody);
    let (id, ct) = (s.m.id.hex(), s.ct.clone());
    let total = ct.len();
    let h: Handler = Arc::new(move |head: &str| {
        let line = head.lines().next().unwrap_or_default();
        if line.split(' ').nth(1) == Some(format!("/b/{id}").as_str()) {
            let (a, b) = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string))
                .and_then(|r| r.split_once('-').map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap())))
                .unwrap_or((0, total - 1));
            let head = http("206 Partial Content", &[("Content-Range", format!("bytes {a}-{b}/{total}")), ("Content-Length", (b - a + 1).to_string())], b"");
            return Raw::Drip(head, ct[a..=b].to_vec());
        }
        base(head)
    });
    let raw = raw_server(&t, Some(h)).await;
    let te = evil_target(&key, raw.port);
    let started = Instant::now();
    let done = tokio::time::timeout(Duration::from_secs(40), read_all(&c, &[te.clone(), tg.clone()], &s.m)).await;
    let Ok((r, got)) = done else {
        panic!("a node that delivered no verified chunk held the read past 40 s (its bulk limit is {:?})", to.bulk(total as u64));
    };
    assert_eq!(r, Ok(sha(&s.plain)), "after {:?}", started.elapsed());
    assert!(got == s.plain);
    // Alone, it is left as too slow, at the first chunk, with nothing handed up.
    let (r, got) = tokio::time::timeout(Duration::from_secs(40), read_all(&c, &[te], &s.m)).await.expect("left in time");
    let fail = r.unwrap_err();
    assert_eq!((fail.tried, fail.delivered), (vec![HbpError::Unreachable("slow")], 0));
    assert!(got.is_empty());
}

/// The node's answer to a multipart start must tile the blob in whole chunks this client
/// can buffer, and its missing-part list may name only parts that exist: any other is
/// refused before a single part is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s4r_a_lying_multipart_start_is_refused() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let me = Ident::new(84, 1);
    let w = writer(&me, 0);
    let s = seal(16 * CHUNK_PLAIN + 5, 52);
    let len = s.ct.len() as u64;
    let part = 16 * CHUNK_CIPHER;
    let parts = len.div_ceil(part);
    assert_eq!(parts, 2);
    let upload = "ab".repeat(16);
    // Each answer breaks one rule only (the others hold for it).
    let starts = [
        (serde_json::json!({ "upload": upload, "part_size": 0, "parts": 0 }), "part size"),
        (serde_json::json!({ "upload": upload, "part_size": part + 1, "parts": len.div_ceil(part + 1) }), "part size"),
        (serde_json::json!({ "upload": upload, "part_size": MAX_PART + CHUNK_CIPHER, "parts": len.div_ceil(MAX_PART + CHUNK_CIPHER) }), "part size"),
        (serde_json::json!({ "upload": upload, "part_size": part, "parts": parts + 1 }), "part size"),
        (serde_json::json!({ "upload": upload, "part_size": part, "parts": parts - 1 }), "part size"),
        (serde_json::json!({ "upload": "../../b", "part_size": part, "parts": parts }), "upload"),
    ];
    let missing = [serde_json::json!([parts]), serde_json::json!([]), serde_json::json!(["0"])];
    let key = SigningKey::from_bytes(&[0x37; 32]);
    let id = s.m.id.hex();
    let scripted = |start: serde_json::Value, missing: serde_json::Value| -> Handler {
        let base = evil(key.clone(), &s, Evil::Honest);
        let id = id.clone();
        Arc::new(move |head: &str| {
            let line = head.lines().next().unwrap_or_default();
            let target = line.split(' ').nth(1).unwrap_or_default();
            if target.starts_with(&format!("/m/{id}?size=")) {
                return Raw::Answer(http("201 Created", &[], start.to_string().as_bytes()));
            }
            if target.starts_with(&format!("/m/{id}/")) && target.ends_with("/done") {
                let body = serde_json::json!({ "error": "parts_missing", "missing": missing });
                return Raw::Answer(http("409 Conflict", &[], body.to_string().as_bytes()));
            }
            if line.starts_with("PUT ") {
                return Raw::Answer(http("200 OK", &[], b"{}"));
            }
            base(head)
        })
    };
    for (start, why) in starts {
        let raw = raw_server(&t, Some(scripted(start.clone(), serde_json::json!([0])))).await;
        let target = evil_target(&key, raw.port);
        let mut resume = None;
        let r = c.put_multipart(&target, &w, &s.index, src(&s), &mut resume).await;
        assert_eq!(r, Err(HbpError::BadAnswer(why)), "{start}");
        assert_eq!(resume, None, "{start}: nothing kept to resume");
        let sent = raw.requests.lock().unwrap().clone();
        assert!(sent.iter().any(|l| l.starts_with("POST /m/")), "{start}: the start was asked ({sent:?})");
        assert!(!sent.iter().any(|l| l.starts_with("PUT ")), "{start}: no part sent ({sent:?})");
    }
    for list in missing {
        let raw = raw_server(&t, Some(scripted(serde_json::json!({}), list.clone()))).await;
        let target = evil_target(&key, raw.port);
        let mut resume = Some(Multipart { upload: upload.clone(), part_size: part, parts });
        let r = c.put_multipart(&target, &w, &s.index, src(&s), &mut resume).await;
        assert_eq!(r, Err(HbpError::BadAnswer("missing")), "{list}");
        let sent = raw.requests.lock().unwrap().clone();
        assert!(sent.iter().any(|l| l.ends_with("/done HTTP/1.1")), "{list}: done was asked ({sent:?})");
        assert!(!sent.iter().any(|l| l.starts_with("PUT ")), "{list}: no part sent ({sent:?})");
    }
}

/// An observer whose owner cancels as soon as the node has seen the first write.
struct CancelOnWrite(Arc<std::sync::atomic::AtomicBool>);

impl UploadObserver for CancelOnWrite {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// C4: every internal retry (a 401 `time` re-sign, a 409 `gone` re-PUT) asks the owner
/// first, so a cancelled upload sends nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s7_retries_ask_cancelled_first() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let me = Ident::new(86, 1);
    let w = writer(&me, 0);
    let s = seal(2 * CHUNK_PLAIN + 9, 53);
    let key = SigningKey::from_bytes(&[0x38; 32]);
    for (status, code) in [("401 Unauthorized", "time"), ("409 Conflict", "gone")] {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let base = evil(key.clone(), &s, Evil::Honest);
        let f2 = flag.clone();
        let handler: Handler = Arc::new(move |head: &str| {
            if head.starts_with("PUT /b/") {
                f2.store(true, Ordering::SeqCst);
                let body = serde_json::json!({ "error": code });
                return Raw::Answer(http(status, &[], body.to_string().as_bytes()));
            }
            base(head)
        });
        let raw = raw_server(&t, Some(handler)).await;
        let target = evil_target(&key, raw.port);
        let r = c.put_single_observed(&target, &w, &s.index, src(&s), Arc::new(CancelOnWrite(flag))).await;
        assert_eq!(r, Err(HbpError::Local("cancelled".into())), "{code}");
        let reqs = raw.requests.lock().unwrap().clone();
        let first = reqs.iter().position(|l| l.starts_with("PUT ")).expect("the first PUT");
        assert_eq!(reqs.len(), first + 1, "{code}: nothing more reaches the node once cancelled (no retry, no clock ask): {reqs:?}");
    }
}

/// A node that answers our status with a refusal turned us away; one that does not answer, or
/// whose proxy says it is down, did not, whatever it said before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16s9_a_refused_status_is_not_a_silent_node() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let key = SigningKey::from_bytes(&[0x39; 32]);
    let says = Arc::new(Mutex::new("403 Forbidden"));
    let s2 = says.clone();
    let handler: Handler = Arc::new(move |_: &str| match *s2.lock().unwrap() {
        "" => Raw::Stall(Vec::new()),
        status => Raw::Answer(http(status, &[], b"{}")),
    });
    let raw = raw_server(&t, Some(handler)).await;
    let target = evil_target(&key, raw.port);
    assert!(!turned_away(&target), "never asked");
    for (answer, refused) in [("403 Forbidden", true), ("502 Bad Gateway", false), ("200 OK", true)] {
        *says.lock().unwrap() = answer;
        assert!(c.status(&target).await.is_err(), "premise: {answer} is no signed status");
        assert_eq!(turned_away(&target), refused, "{answer}");
    }
    *says.lock().unwrap() = "";
    let silent = c.status(&target).await;
    assert!(matches!(silent, Err(HbpError::Unreachable(_))), "premise: it says nothing: {:?}", silent.err());
    assert!(!turned_away(&target), "silent now, whatever it said last");
}

/// A later node says 410 for a blob that was removed. Every read, the delete and the abort take
/// it for "gone", exactly as a 404, so nothing retries it as if the node were down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sn_a_410_reads_as_gone_like_a_404() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let me = Ident::new(96, 1);
    let w = writer(&me, 0);
    let s = seal(2 * CHUNK_PLAIN + 9, 54);
    let key = SigningKey::from_bytes(&[0x48; 32]);
    let (_good, tg) = honest(&t, &s).await;
    let opener = c.open(&tg, &s.m).await.expect("premise: the index is right");
    for status in ["404 Not Found", "410 Gone"] {
        // The node still answers its status and serves the index; the blob itself is gone.
        let base = evil(key.clone(), &s, Evil::Honest);
        let blob_only: Handler = Arc::new(move |head: &str| match head.split(' ').nth(1) {
            Some(p) if p.starts_with("/status") || p.ends_with(".idx") => base(head),
            _ => Raw::Answer(http(status, &[], br#"{"error":"removed"}"#)),
        });
        let raw = raw_server(&t, Some(blob_only)).await;
        let target = evil_target(&key, raw.port);
        assert_eq!(c.head(&target, &s.m.id).await, Ok(None), "{status}");
        let fail = c.read_span(&target, &s.m, &opener, 0, 5, &mut |_: &[u8]| Ok(())).await.unwrap_err();
        assert_eq!((fail.tried.clone(), fail.gone_everywhere()), (vec![HbpError::Gone], true), "{status}");
        assert_eq!(c.delete(&target, &w, &s.m.id).await, Err(HbpError::Gone), "{status}");
        assert_eq!(c.abort_multipart(&target, &w, &s.m.id, &"ab".repeat(16)).await, Ok(false), "{status}");
        let look = c.probe_health(&target, &[(s.m.id, s.ct.len() as u64)]).await;
        assert_eq!((look.answers, look.holds), (true, Some(false)), "{status}: the node works, the blob is not there");
        // Another node that has it still serves it.
        let (r, got) = read_all(&c, &[target, tg.clone()], &s.m).await;
        assert!(r == Ok(sha(&s.plain)) && got == s.plain, "{status}: {r:?}");

        let base = evil(key.clone(), &s, Evil::Honest);
        let no_index: Handler = Arc::new(move |head: &str| {
            if head.starts_with("GET /status") { base(head) } else { Raw::Answer(http(status, &[], b"")) }
        });
        let raw = raw_server(&t, Some(no_index)).await;
        assert_eq!(c.open(&evil_target(&key, raw.port), &s.m).await.err(), Some(HbpError::Gone), "{status}");
    }
}

/// An open upload is over only when the node says so by name: a 404 or 410 about anything else
/// neither starts it again nor calls it stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sn_an_upload_starts_over_only_when_the_node_names_it_expired() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let me = Ident::new(100, 1);
    let w = writer(&me, 0);
    let s = seal(16 * CHUNK_PLAIN + 5, 55);
    let key = SigningKey::from_bytes(&[0x49; 32]);
    let part = 16 * CHUNK_CIPHER;
    let held = Multipart { upload: "ab".repeat(16), part_size: part, parts: 2 };
    for (status, code, over) in [
        ("404 Not Found", "no_upload", true),
        ("410 Gone", "upload_expired", true),
        ("404 Not Found", "removed", false),
        ("410 Gone", "removed", false),
    ] {
        // `/done` or, with it asking for part 0, the part itself gets the answer.
        for at_part in [false, true] {
            let base = evil(key.clone(), &s, Evil::Honest);
            let handler: Handler = Arc::new(move |head: &str| {
                let line = head.lines().next().unwrap_or_default();
                let refusal = || Raw::Answer(http(status, &[], serde_json::json!({ "error": code }).to_string().as_bytes()));
                if line.contains("/done ") {
                    if at_part { Raw::Answer(http("409 Conflict", &[], br#"{"error":"parts_missing","missing":[0]}"#)) } else { refusal() }
                } else if line.starts_with("PUT /m/") {
                    refusal()
                } else if line.starts_with("POST /m/") {
                    Raw::Answer(http("507 Insufficient Storage", &[], br#"{"error":"no_room"}"#))
                } else {
                    base(head)
                }
            });
            let raw = raw_server(&t, Some(handler)).await;
            let mut resume = Some(held.clone());
            let r = c.put_multipart(&evil_target(&key, raw.port), &w, &s.index, src(&s), &mut resume).await;
            let asked_again = raw.requests.lock().unwrap().iter().any(|l| l.contains("?size="));
            assert_eq!(asked_again, over, "{status} {code} (part: {at_part})");
            let want = if over {
                HbpError::Denied { status: 507, code: "no_room".into() }
            } else {
                HbpError::Denied { status: status[..3].parse().unwrap(), code: code.into() }
            };
            assert_eq!(r, Err(want), "{status} {code} (part: {at_part})");
            assert_eq!(resume, (!over).then(|| held.clone()), "{status} {code} (part: {at_part})");
        }
    }
}

// ── the real node (Unix) ────────────────────────────────────────────────────

#[cfg(unix)]
mod real {
    use std::sync::atomic::AtomicU64;

    use hollow_blobd::config::{Config, Tls as NodeTls, CONN_IDLE, CONN_MAX_AGE, DEFAULT_BUDGETS, MIB};

    use super::*;

    fn timeouts() -> Timeouts {
        Timeouts {
            connect: Duration::from_secs(5),
            small: Duration::from_secs(10),
            idle: Duration::from_secs(10),
            bulk_base: Duration::from_secs(60),
            bulk_floor_bps: 64 * 1024,
        }
    }


    /// A real node on a loopback port with its own data directory and a clock tests move.
    struct TNode {
        port: u16,
        node: Arc<hollow_blobd::Node>,
        now: Arc<AtomicU64>,
        running: Option<hollow_blobd::server::Running>,
        dir: TestDir,
    }

    impl TNode {
        async fn start(t: &TlsMat, listen: Option<SocketAddr>, tweak: impl FnOnce(&mut Config)) -> TNode {
            let dir = tempdir().unwrap();
            let data = dir.path().join("node");
            let mut cfg = Config {
                node_key_file: data.join("node.key"),
                data,
                listen: listen.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap()),
                tls: NodeTls::Rustls { cert: t.cert.clone(), key: t.key.clone() },
                public_url: "https://own.test/".into(),
                quota_bytes: 64 * MIB,
                max_file_bytes: Some(500 * MIB),
                budgets: DEFAULT_BUDGETS,
                max_connections: 64,
                conns_per_ip: None,
                debug_log: false,
                conn_idle: CONN_IDLE,
                conn_max_age: CONN_MAX_AGE,
            };
            tweak(&mut cfg);
            let now = Arc::new(AtomicU64::new(now_s()));
            let n2 = now.clone();
            let key = hollow_blobd::load_or_create_node_key(&cfg.node_key_file).unwrap();
            let node = hollow_blobd::Node::open(cfg, key, Arc::new(move || n2.load(Ordering::SeqCst))).unwrap();
            let running = hollow_blobd::server::start(node.clone()).await.unwrap();
            TNode { port: running.addr.port(), node, now, running: Some(running), dir }
        }

        async fn token(&self) -> String {
            let token = {
                let store = self.node.store.lock().unwrap();
                hollow_blobd::mint_setup_token(&store, &self.node.node_pub).unwrap().0
            };
            self.node.reload_authority_if_changed().await;
            token
        }

        fn endpoint(&self, host: &str) -> String {
            format!("https://{host}:{}/", self.port)
        }

        fn blob_file(&self, id: &BlobId) -> std::path::PathBuf {
            let h = id.hex();
            self.dir.path().join("node").join("blobs").join(&h[0..2]).join(&h[2..4]).join(&h)
        }

        fn advance(&self, s: u64) {
            self.now.fetch_add(s, Ordering::SeqCst);
        }

        async fn stop(&mut self) {
            if let Some(r) = self.running.take() {
                r.shutdown().await;
            }
        }
    }

    /// `me` (device 0) claims `n` at `own.test`: the key trusted on first use.
    async fn claim(c: &HbpClient, n: &TNode, me: &Ident) -> NodeTarget {
        let token = n.token().await;
        let addr = storage_nodes::claim(c, &me.d[0], &n.endpoint("own.test"), &token, &me.roster()).await.unwrap();
        assert_eq!(addr.key, hex::encode(n.node.node_pub), "the key the node showed on first use");
        NodeTarget { addr, own: true }
    }


    fn friend_of(t: &NodeTarget) -> NodeTarget {
        let port = reqwest::Url::parse(&t.addr.endpoint).unwrap().port().unwrap();
        NodeTarget { addr: NodeAddr { key: t.addr.key.clone(), endpoint: format!("https://friend.test:{port}/") }, own: false }
    }


    /// Upload, HEAD, whole and ranged reads (RFC 7233 edges: first byte, last byte, a chunk
    /// boundary, one whole chunk, everything), a re-upload joining the held blob, and a
    /// friend reading the same node at its public name.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_a_blob_goes_up_and_reads_back_by_any_range() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |_| {}).await;
        let me = Ident::new(60, 1);
        let target = claim(&c, &n, &me).await;
        let s = seal(3 * CHUNK_PLAIN + 12_345, 1);
        let w = writer(&me, 0);

        let up = c.upload(&target.addr, true, &w, &s.index, src(&s), &mut None).await.unwrap();
        assert_eq!((up.id, up.stored, up.idx_len), (s.m.id, Stored::New, s.index.as_bytes().len()));
        assert_eq!(c.head(&target, &s.m.id).await, Ok(Some(s.ct.len() as u64)));
        let (r, got) = read_all(&c, std::slice::from_ref(&target), &s.m).await;
        assert_eq!(r, Ok(sha(&s.plain)));
        assert!(got == s.plain, "the whole file reads back");

        let size = s.m.size;
        let c1 = CHUNK_PLAIN;
        for (a, b) in [(0, 1), (size - 1, size), (c1 - 1, c1 + 1), (c1, 2 * c1), (2 * c1 + 5, size), (0, size), (c1 + 3, c1 + 4)] {
            let (r, got) = read_range(&c, std::slice::from_ref(&target), &s.m, a, b).await;
            assert_eq!(r, Ok(()), "{a}..{b}");
            assert!(got == s.plain[a as usize..b as usize], "{a}..{b} reads exactly its bytes");
        }
        let (r, got) = read_range(&c, std::slice::from_ref(&target), &s.m, 5, 5).await;
        assert!(r.unwrap_err().tried.iter().all(|e| matches!(e, HbpError::Local(_))) && got.is_empty(), "an empty range is ours to refuse");

        let friend = friend_of(&target);
        let (r, got) = read_all(&c, std::slice::from_ref(&friend), &s.m).await;
        assert_eq!(r, Ok(sha(&s.plain)), "a friend reads the same node at its public name");
        assert!(got == s.plain);
        assert!(health(&friend).is_some_and(|h| h.reachable && h.answers));
        assert_eq!(c.delete(&friend, &w, &s.m.id).await, Err(HbpError::Refused("not our node")), "no pass is shown to a friend's node");

        assert_eq!(c.put(&target, &w, &s.index, src(&s), &mut None).await, Ok(Stored::Held), "a re-upload joins the held blob");
        let empty = seal(0, 2);
        assert_eq!(c.put(&target, &w, &empty.index, src(&empty), &mut None).await, Ok(Stored::New));
        let (r, got) = read_all(&c, std::slice::from_ref(&target), &empty.m).await;
        assert_eq!(r, Ok(sha(b"")), "an empty file is one empty chunk");
        assert!(got.is_empty());

        assert_eq!(c.delete(&target, &w, &s.m.id).await, Ok(true));
        assert_eq!(c.head(&target, &s.m.id).await, Ok(None));
    }

    /// A chunk that does not verify is never handed up: the read stops at the chunk before
    /// it and the next source carries on from that chunk, so the file arrives whole and once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_a_tampered_chunk_falls_over_to_the_next_source() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let (a, b) = (TNode::start(&t, None, |_| {}).await, TNode::start(&t, None, |_| {}).await);
        let me = Ident::new(62, 1);
        let (ta, tb) = (claim(&c, &a, &me).await, claim(&c, &b, &me).await);
        let s = seal(3 * CHUNK_PLAIN + 99, 3);
        let w = writer(&me, 0);
        assert_eq!(c.put(&ta, &w, &s.index, src(&s), &mut None).await, Ok(Stored::New));
        assert_eq!(c.put(&tb, &w, &s.index, src(&s), &mut None).await, Ok(Stored::New));
        // Node A's disk is changed under it: one byte of chunk 1.
        let path = a.blob_file(&s.m.id);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[(CHUNK_CIPHER + 100) as usize] ^= 0x80;
        std::fs::write(&path, &bytes).unwrap();

        let (r, got) = read_all(&c, std::slice::from_ref(&ta), &s.m).await;
        let fail = r.unwrap_err();
        assert_eq!(fail.tried, vec![HbpError::WrongBytes(BlobError::ChunkHash)]);
        assert_eq!(fail.delivered, CHUNK_PLAIN);
        assert!(got == s.plain[..CHUNK_PLAIN as usize], "only the verified first chunk was handed up");

        let (r, got) = read_all(&c, &[ta.clone(), tb.clone()], &s.m).await;
        assert_eq!(r, Ok(sha(&s.plain)), "node B finished the read");
        assert!(got == s.plain, "every byte once, in order");
        let (r, got) = read_range(&c, &[ta.clone(), tb.clone()], &s.m, CHUNK_PLAIN - 10, 2 * CHUNK_PLAIN + 10).await;
        assert_eq!(r, Ok(()));
        assert!(got == s.plain[(CHUNK_PLAIN - 10) as usize..(2 * CHUNK_PLAIN + 10) as usize]);

        // A reference whose key the index was not committed to fails alike everywhere: it
        // stops at the first source, never tries the next, and marks no node.
        let wrong = BlobMaterial { id: s.m.id, key: BlobKey::from_bytes(&[9; 32]), prefix: s.m.prefix, size: s.m.size };
        let (r, got) = read_all(&c, &[tb, ta], &wrong).await;
        let fail = r.unwrap_err();
        assert_eq!(fail.tried, vec![HbpError::BadRef(BlobError::KeyMismatch)]);
        assert!(fail.bad_ref() && got.is_empty());
    }


    /// Q12: the key is trusted on first use (the claim); a status signed by another key is
    /// refused; once the endpoint answers for another node, every request to it is refused
    /// and the change is surfaced, until the person trusts the new key.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_a_node_key_change_after_first_use_is_refused_and_surfaced() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let mut first = TNode::start(&t, None, |_| {}).await;
        let me = Ident::new(68, 1);
        let target = claim(&c, &first, &me).await;
        assert_eq!(hbp_auth::node_fingerprint(&target.addr.key_bytes().unwrap()), hollow_blobd::node_fingerprint(&first.node.node_pub));
        let s = seal(CHUNK_PLAIN + 1, 8);
        let w = writer(&me, 0);
        assert_eq!(c.put(&target, &w, &s.index, src(&s), &mut None).await, Ok(Stored::New));
        assert!(!health(&target).unwrap().key_changed);

        // Another node takes over the same address.
        let at: SocketAddr = format!("127.0.0.1:{}", first.port).parse().unwrap();
        first.stop().await;
        let second = TNode::start(&t, Some(at), |_| {}).await;
        assert_ne!(second.node.node_pub, first.node.node_pub);
        c.forget_pins();
        storage_nodes::forget_clock(&target.addr);
        assert_eq!(c.status(&target).await.unwrap_err(), HbpError::KeyChanged);
        assert!(key_changed(&target));
        let h = health(&target).unwrap();
        assert!(h.key_changed && !h.answers, "surfaced for S8: {h:?}");
        assert_eq!(c.head(&target, &s.m.id).await, Err(HbpError::KeyChanged));
        assert_eq!(c.put(&target, &w, &s.index, src(&s), &mut None).await, Err(HbpError::KeyChanged));
        let (r, _) = read_all(&c, std::slice::from_ref(&target), &s.m).await;
        assert_eq!(r.unwrap_err().tried, vec![HbpError::KeyChanged]);
        // Trusting the new key is a new target, which works.
        let fresh = NodeTarget { addr: NodeAddr { key: hex::encode(second.node.node_pub), endpoint: target.addr.endpoint.clone() }, own: true };
        assert!(c.status(&fresh).await.is_ok());
        assert!(health(&fresh).is_some_and(|h| h.answers && !h.key_changed));
    }

    /// REVIEW PROOF (S8 F2): the address briefly answers for another key, then the node
    /// comes back under the key we trusted. The person re-runs the connect dialog,
    /// compares the SAME fingerprint, and connect says Ok; `spawn_connect` then clears the
    /// mark for exactly that (endpoint, key), so our node works again without a restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn rev_s8_reconfirming_the_trusted_key_after_a_flap_clears_the_mark() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let mut first = TNode::start(&t, None, |_| {}).await;
        let me = Ident::new(92, 1);
        let target = claim(&c, &first, &me).await;
        assert!(c.status(&target).await.is_ok());
        let at: SocketAddr = format!("127.0.0.1:{}", first.port).parse().unwrap();
        let (key_file, data) = (first.dir.path().join("node").join("node.key"), first.dir.path().join("node"));
        first.stop().await;

        // Someone else answers at the address for a while (another key signs our challenge).
        let mut other = TNode::start(&t, Some(at), |_| {}).await;
        let theirs = NodeTarget { addr: NodeAddr { key: hex::encode(other.node.node_pub), endpoint: target.addr.endpoint.clone() }, own: true };
        c.forget_pins();
        storage_nodes::forget_clock(&target.addr);
        assert_eq!(c.status(&target).await.unwrap_err(), HbpError::KeyChanged);
        other.stop().await;

        // Our node is back, same key and data.
        let _back = TNode::start(&t, Some(at), move |cfg| {
            cfg.node_key_file = key_file;
            cfg.data = data;
        })
        .await;
        c.forget_pins();
        storage_nodes::forget_clock(&target.addr);
        // The S8 dialog: probe shows the trusted fingerprint, the person confirms it.
        let p = crate::node::node_connect::probe(&c, &target.addr.endpoint, crate::node::types::now_ms()).await.unwrap();
        assert_eq!(p.addr, target.addr, "the probe proves the key we trusted");
        let id = p.addr.node_id().unwrap();
        let got = crate::node::node_connect::connect(&c, &me.d[0], &me.roster(), &target.addr.endpoint, &id, "", crate::node::types::now_ms()).await;
        assert_eq!(got, Ok(target.addr.clone()), "connect re-trusts the same key");
        // What spawn_connect does once the node is set as ours again.
        forget_key_changed(&target);
        assert!(c.status(&target).await.is_ok(), "our node stays refused after the person re-trusted its key: {:?}", c.status(&target).await);
        assert!(health(&target).is_some_and(|h| !h.key_changed), "Settings stops saying the key changed");
        // Only that key: another one at the address is still a changed key.
        mark_key_changed(&theirs);
        forget_key_changed(&target);
        assert!(key_changed(&theirs), "the mark of another key at the address stays");
    }

    /// A device the roster removed writes nothing more: the node refuses it with a code the
    /// caller reads as revoked, and nothing is kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_a_revoked_pass_is_refused_cleanly() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |_| {}).await;
        let me = Ident::new(70, 2);
        let target = claim(&c, &n, &me).await;
        let (one, two) = (seal(1000, 9), seal(2000, 10));
        let thief = writer(&me, 1);
        assert_eq!(c.put(&target, &thief, &one.index, src(&one), &mut None).await, Ok(Stored::New));

        let mut r = me.roster();
        me.remove(&mut r, 0, 1);
        storage_nodes::push_roster(&c, &me.d[0], &target.addr, &r).await.unwrap();

        let e = c.put(&target, &thief, &two.index, src(&two), &mut None).await.unwrap_err();
        assert_eq!(e, HbpError::Denied { status: 403, code: "not_counted".into() });
        assert!(e.revoked());
        assert_eq!(c.head(&target, &two.m.id).await, Ok(None), "nothing kept");
        assert!(c.delete(&target, &thief, &one.m.id).await.unwrap_err().revoked());
        assert_eq!(c.put(&target, &writer(&me, 0), &two.index, src(&two), &mut None).await, Ok(Stored::New), "the counted device still writes");
    }

    /// An evicted blob is an honest "gone": every source says so, the health probe says the
    /// node no longer holds it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_an_evicted_blob_reads_as_gone() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |cfg| cfg.quota_bytes = 5 * MIB).await;
        let me = Ident::new(72, 1);
        let target = claim(&c, &n, &me).await;
        let w = writer(&me, 0);
        let blobs: Vec<Sealed> = (0..3).map(|i| seal(2 * CHUNK_PLAIN, 20 + i)).collect();
        for b in &blobs {
            assert_eq!(c.put(&target, &w, &b.index, src(b), &mut None).await, Ok(Stored::New));
            n.advance(2);
        }
        let (r, got) = read_all(&c, std::slice::from_ref(&target), &blobs[0].m).await;
        let fail = r.unwrap_err();
        assert!(fail.gone_everywhere() && !fail.bad_ref() && got.is_empty(), "{fail:?}");
        assert_eq!(c.head(&target, &blobs[0].m.id).await, Ok(None));
        let (r, _) = read_all(&c, std::slice::from_ref(&target), &blobs[2].m).await;
        assert!(r.is_ok(), "the newest stays");

        let gone = c.probe_health(&target, &[(blobs[0].m.id, blobs[0].ct.len() as u64)]).await;
        assert_eq!((gone.answers, gone.accepting, gone.holds, gone.reachable), (true, true, Some(false), true));
        let kept = c.probe_health(&target, &[(blobs[2].m.id, blobs[2].ct.len() as u64)]).await;
        assert_eq!(kept.holds, Some(true));
    }

    /// A source whose reads fail from `cut` on, while `cut` is set.
    struct Flaky {
        ct: Arc<Vec<u8>>,
        cut: AtomicU64,
    }

    impl CipherSource for Flaky {
        fn len(&self) -> u64 {
            self.ct.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
            if offset >= self.cut.load(Ordering::SeqCst) {
                return Err("cut".into());
            }
            self.ct.as_ref().read_at(offset, buf)
        }
    }

    /// Multipart: a cut upload resumes where the node's count of verified parts says; one
    /// the node let go after six idle hours starts over; the file reads back whole.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_multipart_resumes_and_restarts_after_an_idle_abort() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |cfg| cfg.quota_bytes = 200 * MIB).await;
        let me = Ident::new(74, 1);
        let target = claim(&c, &n, &me).await;
        let w = writer(&me, 0);

        for (round, idle) in [(0u8, false), (1, true)] {
            let s = seal(33 * CHUNK_PLAIN + 3, 30 + round);
            let part = 16 * CHUNK_CIPHER;
            let flaky = Arc::new(Flaky { ct: s.ct.clone(), cut: AtomicU64::new(part) });
            let mut resume = None;
            let e = c.put_multipart(&target, &w, &s.index, flaky.clone(), &mut resume).await.unwrap_err();
            assert!(matches!(e, HbpError::Unreachable(_)), "{e:?}");
            let mp = resume.clone().expect("the upload is kept to resume");
            assert_eq!((mp.part_size, mp.parts), (part, 3));
            if idle {
                n.advance(7 * 3600);
                assert_eq!(hollow_blobd::http::abort_idle_uploads(&n.node).await, 1);
            }
            flaky.cut.store(u64::MAX, Ordering::SeqCst);
            assert_eq!(c.put_multipart(&target, &w, &s.index, flaky.clone(), &mut resume).await, Ok(Stored::New));
            assert_eq!(resume, None);
            let (r, got) = read_all(&c, std::slice::from_ref(&target), &s.m).await;
            assert_eq!(r, Ok(sha(&s.plain)), "round {round}");
            assert!(got == s.plain);
        }
    }

    /// A file over the node's own limit is refused before it is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4_a_file_over_the_nodes_limit_is_never_sent() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |cfg| cfg.max_file_bytes = Some(MIB)).await;
        let me = Ident::new(76, 1);
        let target = claim(&c, &n, &me).await;
        let s = seal(2 * CHUNK_PLAIN, 40);
        let src = Arc::new(Flaky { ct: s.ct.clone(), cut: AtomicU64::new(0) });
        assert_eq!(
            c.put(&target, &writer(&me, 0), &s.index, src, &mut None).await,
            Err(HbpError::Denied { status: 413, code: "file_limit".into() }),
            "refused without reading a byte (the source would fail any read)"
        );
        assert_eq!(n.node.stats.stored.load(Ordering::SeqCst), 0);
    }

    struct SlowSource {
        ct: Arc<Vec<u8>>,
    }

    impl CipherSource for SlowSource {
        fn len(&self) -> u64 {
            self.ct.len() as u64
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(600));
            self.ct.as_ref().read_at(offset, buf)
        }
    }

    /// An upload whose body takes longer than the idle limit to send, but keeps moving well
    /// above the rate floor, lands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s4r_an_upload_slower_than_the_idle_limit_still_lands() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        // The answer to a write comes only after its body, about 5.4 s here: past the idle
        // and small limits, well inside the bulk one.
        let to = Timeouts { connect: Duration::from_secs(5), small: Duration::from_secs(3), idle: Duration::from_secs(2), bulk_base: Duration::from_secs(60), bulk_floor_bps: 64 * 1024 };
        let c = client(&t, &lookup, to);
        let n = TNode::start(&t, None, |_| {}).await;
        let me = Ident::new(80, 1);
        let target = claim(&c, &n, &me).await;
        let s = seal(8 * CHUNK_PLAIN, 50);
        let slow: Arc<dyn CipherSource> = Arc::new(SlowSource { ct: s.ct.clone() });
        let started = Instant::now();
        let r = c.put(&target, &writer(&me, 0), &s.index, slow, &mut None).await;
        assert_eq!(r, Ok(Stored::New), "9 pieces at 600 ms each (about 5.4 s, ~1.5 MiB/s), idle 2 s, bulk limit {:?}; took {:?}", to.bulk(s.ct.len() as u64), started.elapsed());
    }

    /// What a placer-like observer saw, in order.
    struct Order {
        ev: Mutex<Vec<String>>,
        fail_start: bool,
    }

    impl UploadObserver for Order {
        fn started<'a>(&'a self, mp: &'a Multipart) -> super::super::ObsFuture<'a, Result<(), String>> {
            Box::pin(async move {
                // A slow save: any part sent meanwhile would show before "started".
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.ev.lock().unwrap().push(format!("started {}", mp.parts));
                if self.fail_start { Err("disk".into()) } else { Ok(()) }
            })
        }
        fn part_done(&self, n: u64, _bytes: u64) {
            self.ev.lock().unwrap().push(format!("part {n}"));
        }
        fn sent(&self, _bytes: u64) {
            let mut ev = self.ev.lock().unwrap();
            if ev.last().map(String::as_str) != Some("sent") {
                ev.push("sent".into());
            }
        }
        fn before_body(&self) -> super::super::ObsFuture<'_, ()> {
            self.ev.lock().unwrap().push("turn".into());
            Box::pin(async {})
        }
        fn between_bodies(&self, bytes: u64) -> super::super::ObsFuture<'_, ()> {
            self.ev.lock().unwrap().push(format!("gap {bytes}"));
            Box::pin(async {})
        }
    }

    fn open_uploads(n: &TNode) -> usize {
        let later = n.now.load(Ordering::SeqCst) + 3 * 86_400;
        n.node.store.lock().unwrap().stale_uploads(later).unwrap().len()
    }

    /// F12b: the resume point is saved (awaited) before part 0's first byte leaves.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s7_no_part_goes_before_the_resume_point_is_saved() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |cfg| cfg.quota_bytes = 200 * MIB).await;
        let me = Ident::new(88, 1);
        let target = claim(&c, &n, &me).await;
        let s = seal(33 * CHUNK_PLAIN + 3, 61);
        let obs = Arc::new(Order { ev: Mutex::new(Vec::new()), fail_start: false });
        let mut resume = None;
        let r = c.put_multipart_observed(&target, &writer(&me, 0), &s.index, src(&s), &mut resume, obs.clone()).await;
        assert_eq!(r, Ok(Stored::New));
        let ev = obs.ev.lock().unwrap().clone();
        assert_eq!(ev.first().map(String::as_str), Some("started 3"), "{ev:?}");
        assert_eq!(ev.iter().filter(|e| e.starts_with("part ")).count(), 3, "{ev:?}");
    }

    /// REVIEW 3 (D16): every body asks its turn before its request opens, and every body,
    /// a single PUT's too, ends with the throttle's gap (so one body at a time keeps the
    /// node's floor and the average comes to the cap).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s7_rev_every_body_asks_its_turn_and_ends_with_its_gap() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |cfg| cfg.quota_bytes = 200 * MIB).await;
        let me = Ident::new(91, 1);
        let target = claim(&c, &n, &me).await;
        let s = seal(33 * CHUNK_PLAIN + 3, 63);
        let obs = Arc::new(Order { ev: Mutex::new(Vec::new()), fail_start: false });
        let r = c.put_multipart_observed(&target, &writer(&me, 0), &s.index, src(&s), &mut None, obs.clone()).await;
        assert_eq!(r, Ok(Stored::New));
        let ev = obs.ev.lock().unwrap().clone();
        let parts: Vec<_> = ev.iter().skip(1).collect::<Vec<_>>().chunks(4).map(|c| c.iter().map(|e| e.split(' ').next().unwrap()).collect::<Vec<_>>()).collect();
        assert_eq!(parts.len(), 3, "{ev:?}");
        assert!(parts.iter().all(|p| *p == ["turn", "sent", "part", "gap"]), "each part: its turn, its body, its gap: {ev:?}");
        let one = seal(2 * CHUNK_PLAIN + 7, 64);
        let obs = Arc::new(Order { ev: Mutex::new(Vec::new()), fail_start: false });
        let r = c.put_observed(&target, &writer(&me, 0), &one.index, src(&one), &mut None, obs.clone()).await;
        assert_eq!(r, Ok(Stored::New));
        let ev = obs.ev.lock().unwrap().clone();
        assert_eq!(ev, ["turn".to_string(), "sent".into(), format!("gap {}", one.ct.len())], "a single PUT asks its turn and keeps its gap");
    }

    /// F12b: a resume point that cannot be saved ends the upload on the node at once (its
    /// reservation goes now, not after six idle hours), and no part is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn s7_a_failed_resume_commit_aborts_the_upload() {
        let t = tls();
        let lookup = Arc::new(MapLookup::default());
        let c = client(&t, &lookup, timeouts());
        let n = TNode::start(&t, None, |cfg| cfg.quota_bytes = 200 * MIB).await;
        let me = Ident::new(90, 1);
        let target = claim(&c, &n, &me).await;
        let s = seal(33 * CHUNK_PLAIN + 3, 62);
        let obs = Arc::new(Order { ev: Mutex::new(Vec::new()), fail_start: true });
        let mut resume = None;
        let r = c.put_multipart_observed(&target, &writer(&me, 0), &s.index, src(&s), &mut resume, obs.clone()).await;
        assert_eq!(r, Err(HbpError::Local("disk".into())));
        assert_eq!(resume, None, "nothing kept to resume");
        assert_eq!(obs.ev.lock().unwrap().clone(), vec!["started 3".to_string()], "no part went");
        assert_eq!(open_uploads(&n), 0, "the node let the upload go");
    }
}

/// S9 BUG B: what this device's lookup of a node's name found is kept for Settings: our own
/// node's name resolving into the home network is noted (it is still dialled), a public
/// answer clears the note, and a name never looked up says nothing.
#[tokio::test]
async fn s9_a_home_network_answer_is_noted_for_our_own_node() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let key = hex::encode([7u8; 32]);
    let own = |endpoint: &str| NodeTarget { addr: NodeAddr { key: key.clone(), endpoint: endpoint.into() }, own: true };
    let endpoint = "https://s9home.test:1/";
    let addr = |endpoint: &str| NodeAddr { key: key.clone(), endpoint: endpoint.into() };
    assert_eq!(resolves_home(endpoint), None, "never looked up");
    assert!(!own_home_network(&addr(endpoint)), "nothing known: no warning");
    assert!(own_home_network(&addr("https://192.168.1.4:8443/")), "a home network literal warns without a lookup");
    lookup.set("s9home.test", &["192.168.1.4"]);
    let _ = c.status(&own(endpoint)).await;
    assert_eq!(resolves_home(endpoint), Some(true), "a home address answered for our own node");
    assert!(own_home_network(&addr(endpoint)), "Settings warns");
    c.forget_pins();
    lookup.set("s9home.test", &[PUBLIC]);
    let _ = c.status(&own(endpoint)).await;
    assert_eq!(resolves_home(endpoint), Some(false), "a public answer clears it");
    assert!(!own_home_network(&addr(endpoint)));
}

/// S9 ISSUE A: right after a connect Settings read "Not answering. Checked just now.":
/// clearing a changed-key mark wrote a fresh health entry with nothing seen, stamped now.
/// Re-trusting a key leaves no reading at all ("Checking"), and the judged status the
/// connect reads at once makes it Working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s9_a_fresh_connect_reads_working_never_not_answering() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let s = seal(10, 6);
    let (_node, target) = honest(&t, &s).await;
    forget_key_changed(&target);
    assert_eq!(health(&target), None, "nothing seen yet: no reading, never a fabricated one");
    mark_key_changed(&target);
    forget_key_changed(&target);
    assert_eq!(health(&target), None, "the old key's reading goes with its mark");
    c.trust_again(&target).await;
    let h = health(&target).expect("a reading");
    assert!(h.answers && h.reachable && !h.key_changed && h.at_ms > 0, "{h:?}");
}

// e16-late: what counts as silent, and what ends it

/// A scripted node serving `s` that answers as an honest one, or not at all while `mute` holds
/// asks to swallow.
async fn mutable(t: &TlsMat, s: &Sealed, key: u8, mute: &Arc<AtomicUsize>) -> (RawServer, NodeTarget) {
    let key = SigningKey::from_bytes(&[key; 32]);
    let (base, mute) = (evil(key.clone(), s, Evil::Honest), mute.clone());
    let handler: Handler = Arc::new(move |head: &str| {
        if mute.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            return Raw::Stall(Vec::new());
        }
        if head.starts_with("PUT /b/") {
            return Raw::Answer(http("201 Created", &[], b"{}"));
        }
        base(head)
    });
    let raw = raw_server(t, Some(handler)).await;
    let target = evil_target(&key, raw.port);
    (raw, target)
}

/// P2-2: a send is judged by whether our node answers now, not by a status it signed minutes
/// ago. Two asks in a row without an answer make it silent, one alone does not, and the first
/// answer ends it. A node known to miss an ask is asked again as a file is picked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)]
async fn e16late_a_silent_node_takes_no_send_however_young_its_status() {
    use crate::node::blob_send::{self, OwnWhy};
    use crate::node::large_send::{refresh_target, set_status_client, REFRESH_AT_END_MS};
    use crate::node::node_offer::{sign_own, ingest_own, tests as off, Ingested, OwnBody};
    let _g = off::guard();
    let (t, lookup, mute) = (tls(), Arc::new(MapLookup::default()), Arc::new(AtomicUsize::new(0)));
    let c = client(&t, &lookup, quick());
    let s = seal(10, 71);
    let (raw, target) = mutable(&t, &s, 0x41, &mute).await;
    let w = off::world(Ident::new(11, 1), &[]);
    let (me, d, at) = (w.me.master(), "12D3KooWe16lateSilent", off::now());
    let own = sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: target.addr.endpoint.clone(), key: target.addr.key.clone(), removed: false }, at);
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &own, at), Ingested::Stored { .. }));
    blob_send::note_relay_floor(d, Some(blob_send::V4_FLOOR));
    // The scripted status names no quota: a node with room, as of now.
    let room = || note_status_for_test(&target, serde_json::json!({ "accepting": true, "quota_bytes": 1u64 << 40 }), crate::node::types::now_ms());
    let route = || blob_send::send_route(&blob_send::route_facts(&w.store, &me, d, &me, true, 40 << 20, None)).own;
    let asks = || raw.requests.lock().unwrap().iter().filter(|l| l.contains("/status")).count();
    set_status_client(Some(c.clone()));

    c.status(&target).await.expect("premise: it answers");
    room();
    assert!(route().is_ok(), "{:?}", route());
    mute.store(usize::MAX, Ordering::SeqCst);
    refresh_target(&target, REFRESH_AT_END_MS, SILENT_ASKS).await;
    assert_eq!(asks(), 1, "a young status of a node that missed nothing is not asked again");

    assert!(c.status(&target).await.is_err(), "premise: one ask got no answer");
    assert!(!silent(&target) && route().is_ok(), "one alone may be a slow answer");
    // The file is picked: asked again, once.
    refresh_target(&target, blob_send::STATUS_FRESH_MS, 1).await;
    assert_eq!(asks(), 3);
    assert!(silent(&target));
    assert_eq!(route(), Err(OwnWhy::NodeDown), "sent to a node just found silent");
    assert!(blob_send::unanswered(&w.store, &me, d, &route()), "a send already sealed waits for it");

    mute.store(0, Ordering::SeqCst);
    refresh_target(&target, REFRESH_AT_END_MS, SILENT_ASKS).await;
    room();
    assert!(!silent(&target) && route().is_ok(), "back, whatever it missed before");

    // At the end of a pass its one slow answer is followed by a good one.
    note_status_for_test(&target, serde_json::json!({}), crate::node::types::now_ms() - REFRESH_AT_END_MS - 1);
    mute.store(1, Ordering::SeqCst);
    refresh_target(&target, REFRESH_AT_END_MS, SILENT_ASKS).await;
    room();
    assert!(route().is_ok(), "one slow answer held a send back");
    note_status_for_test(&target, serde_json::json!({}), crate::node::types::now_ms() - REFRESH_AT_END_MS - 1);
    mute.store(usize::MAX, Ordering::SeqCst);
    refresh_target(&target, REFRESH_AT_END_MS, SILENT_ASKS).await;
    room();
    assert_eq!(route(), Err(OwnWhy::NodeDown), "it does not answer at the end of the pass");

    note_worked(&target);
    assert!(route().is_ok(), "premise");
    note_refused(&target);
    assert_eq!(route(), Err(OwnWhy::NodeDown), "it turned us away after that status");
    assert!(!blob_send::unanswered(&w.store, &me, d, &route()), "which is an answer: nothing waits for it");
    set_status_client(None);
}

/// An ask the judge gives up on counts as unanswered, though the client itself waits longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)]
async fn e16late_an_ask_cut_short_is_an_unanswered_one() {
    let _g = crate::node::node_offer::tests::guard();
    let (t, lookup, mute) = (tls(), Arc::new(MapLookup::default()), Arc::new(AtomicUsize::new(usize::MAX)));
    let c = client(&t, &lookup, Timeouts { small: Duration::from_secs(60), idle: Duration::from_secs(60), ..quick() });
    let s = seal(10, 72);
    let (_raw, target) = mutable(&t, &s, 0x42, &mute).await;
    crate::node::large_send::set_status_client(Some(c));
    crate::node::large_send::refresh_target(&target, 60_000, 1).await;
    crate::node::large_send::set_status_client(None);
    assert_eq!(health(&target).map(|h| (h.answers, h.unanswered)), Some((false, 1)));
}

/// A refusal or a changed key is no silence, and a proxy's word that the node is down is one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16late_a_refusal_is_no_silence_and_a_dead_proxy_backend_is() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let key = SigningKey::from_bytes(&[0x43; 32]);
    let says = Arc::new(Mutex::new("502 Bad Gateway"));
    let s2 = says.clone();
    let raw = raw_server(&t, Some(Arc::new(move |_: &str| Raw::Answer(http(*s2.lock().unwrap(), &[], b"{}"))))).await;
    let target = evil_target(&key, raw.port);
    for _ in 0..SILENT_ASKS {
        assert!(!silent(&target));
        let _ = c.status(&target).await;
    }
    assert!(silent(&target), "the proxy answers for a node that does not");
    *says.lock().unwrap() = "403 Forbidden";
    let _ = c.status(&target).await;
    assert!(!silent(&target) && turned_away(&target));
}

/// P2-3: a node that takes an upload or serves a right byte is working, whatever an ask before
/// made of it; a wrong byte or a refused write says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16late_what_the_node_does_for_us_ends_a_failed_reading() {
    let (t, lookup, mute) = (tls(), Arc::new(MapLookup::default()), Arc::new(AtomicUsize::new(0)));
    let c = client(&t, &lookup, quick());
    let me = Ident::new(87, 1);
    let w = writer(&me, 0);
    let s = seal(2 * CHUNK_PLAIN + 9, 73);
    let (_raw, target) = mutable(&t, &s, 0x44, &mute).await;
    c.status(&target).await.expect("its clock is known from here on");
    let fail = async || {
        mute.store(1, Ordering::SeqCst);
        assert!(c.status(&target).await.is_err());
        assert_eq!(health(&target).map(|h| (h.answers, h.reachable, h.unanswered)), Some((false, false, 1)), "premise");
    };
    let works = || health(&target).map(|h| (h.answers, h.accepting, h.reachable, h.unanswered)) == Some((true, true, true, 0));

    fail().await;
    let before = health(&target).unwrap().worked_ms;
    c.put_single_observed(&target, &w, &s.index, src(&s), Arc::new(NoObserver)).await.expect("the upload lands");
    assert!(works(), "it took an upload and still reads as not answering: {:?}", health(&target));
    assert!(health(&target).unwrap().worked_ms >= before);
    fail().await;
    let opener = c.open(&target, &s.m).await.expect("the index lands");
    assert!(works(), "the card reads the node's state as the download starts: {:?}", health(&target));
    fail().await;
    let mut got = Vec::new();
    c.read_span(&target, &s.m, &opener, 0, s.m.size, &mut |b| { got.extend_from_slice(b); Ok(()) }).await.expect("the bytes land");
    assert!(got == s.plain && works());

    fail().await;
    let bad = raw_server(&t, Some(evil(SigningKey::from_bytes(&[0x45; 32]), &s, Evil::Tamper(0)))).await;
    let liar = evil_target(&SigningKey::from_bytes(&[0x45; 32]), bad.port);
    let read = c.read_span(&liar, &s.m, &opener, 0, s.m.size, &mut |_| Ok(())).await;
    assert!(read.is_err());
    let after = health(&liar).unwrap().worked_ms;
    let _ = c.read_span(&liar, &s.m, &opener, 0, s.m.size, &mut |_| Ok(())).await;
    assert_eq!(health(&liar).unwrap().worked_ms, after, "a wrong byte is no work");
}

/// A node that goes silent between its status and the look at what it holds has not lost
/// anything: "holds nothing" would outlive its return, since no upload clears that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e16late_a_probe_cut_short_never_says_the_node_lost_files() {
    let t = tls();
    let lookup = Arc::new(MapLookup::default());
    let c = client(&t, &lookup, quick());
    let s = seal(10, 74);
    let key = SigningKey::from_bytes(&[0x46; 32]);
    let head = Arc::new(Mutex::new(None::<&str>));
    let (base, h2) = (evil(key.clone(), &s, Evil::Honest), head.clone());
    let raw = raw_server(&t, Some(Arc::new(move |line: &str| match (line.starts_with("HEAD "), *h2.lock().unwrap()) {
        (true, Some(status)) => Raw::Answer(http(status, &[], b"")),
        (true, None) => Raw::Stall(Vec::new()),
        _ => base(line),
    })))
    .await;
    let target = evil_target(&key, raw.port);
    let expect = [(s.m.id, s.ct.len() as u64)];
    let look = c.probe_health(&target, &expect).await;
    assert_eq!((look.answers, look.holds), (false, None), "it went silent");
    *head.lock().unwrap() = Some("503 Service Unavailable");
    assert_eq!(c.probe_health(&target, &expect).await.holds, None);
    *head.lock().unwrap() = Some("404 Not Found");
    let look = c.probe_health(&target, &expect).await;
    assert_eq!((look.answers, look.holds), (true, Some(false)), "it says it has not got it");
}

/// One refusal (a proxy's 404 while the node restarts behind it), then the node is fine again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)]
async fn e16late_a_refused_status_is_asked_again_when_a_file_is_picked() {
    use crate::node::blob_send;
    use crate::node::large_send::{refresh_target, set_status_client};
    use crate::node::node_offer::{sign_own, ingest_own, tests as off, Ingested, OwnBody};
    let _g = off::guard();
    let (t, lookup) = (tls(), Arc::new(MapLookup::default()));
    let c = client(&t, &lookup, quick());
    let s = seal(10, 75);
    let key = SigningKey::from_bytes(&[0x47; 32]);
    let down = Arc::new(AtomicUsize::new(0));
    let (base, d2) = (evil(key.clone(), &s, Evil::Honest), down.clone());
    let handler: Handler = Arc::new(move |line: &str| {
        if d2.load(Ordering::SeqCst) > 0 { Raw::Answer(http("404 Not Found", &[], b"404 page not found")) } else { base(line) }
    });
    let raw = raw_server(&t, Some(handler)).await;
    let target = evil_target(&key, raw.port);
    let w = off::world(Ident::new(12, 1), &[]);
    let (me, d, at) = (w.me.master(), "12D3KooWe16lateRefused", off::now());
    let own = sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: target.addr.endpoint.clone(), key: target.addr.key.clone(), removed: false }, at);
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &own, at), Ingested::Stored { .. }));
    blob_send::note_relay_floor(d, Some(blob_send::V4_FLOOR));
    let room = || note_status_for_test(&target, serde_json::json!({ "accepting": true, "quota_bytes": 1u64 << 40 }), crate::node::types::now_ms());
    let route = || blob_send::send_route(&blob_send::route_facts(&w.store, &me, d, &me, true, 40 << 20, None)).own;
    let asks = || raw.requests.lock().unwrap().iter().filter(|l| l.contains("/status")).count();
    set_status_client(Some(c.clone()));
    c.status(&target).await.expect("premise");
    room();
    assert!(route().is_ok(), "premise");
    down.store(1, Ordering::SeqCst);
    assert!(c.status(&target).await.is_err(), "premise: one refusal");
    down.store(0, Ordering::SeqCst);
    let before = asks();
    refresh_target(&target, blob_send::STATUS_FRESH_MS, 1).await;
    room();
    let route_picked = route();
    // Refused every time it is asked, it stays refused, and nothing asks for ever.
    down.store(1, Ordering::SeqCst);
    note_refused(&target);
    let again = asks();
    refresh_target(&target, blob_send::STATUS_FRESH_MS, SILENT_ASKS).await;
    set_status_client(None);
    assert_eq!(again - before, 1, "the node works, nobody asked it");
    assert!(route_picked.is_ok(), "{route_picked:?}");
    assert_eq!(asks() - again, SILENT_ASKS as usize);
    assert!(route().is_err() && turned_away(&target));
}
