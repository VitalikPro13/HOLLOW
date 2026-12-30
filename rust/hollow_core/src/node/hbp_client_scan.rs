//! Platform-independent checks of the HBP client: the log source scan (plan section 11:
//! no blob id, pass material or node endpoint in any `hollow_log!` line), the range and
//! address rules, and the error texts.

use super::*;

/// Identifiers no `hollow_log!` anywhere may format: what names a blob, a pass or a node,
/// and what names where a request went (a URL, a host, a reqwest error, whose text holds
/// the URL).
const FORBIDDEN: &[&str] = &[
    "blob_id", "blob_ids", "blob_ref", "blobref", "blob_key", "blob_pin", "pin_salt", "endpoint", "endpoints",
    "node_endpoint", "pass_wire", "hbp_pass", "hbp_sig", "node_key", "node_addr", "upload_id", "BlobId", "BlobRef",
    "BlobKey", "BlobIndex", "BlobMaterial", "NodeAddr", "NodeTarget", "NodeRequest", "Pass", "StoragePass", "Multipart",
    "url", "uri", "host", "reqwest",
];
/// Honest log lines outside the storage files that format a name [`FORBIDDEN`] holds, with
/// why they name no storage node.
const ALLOWED_ELSEWHERE: &[(&str, &str, &str)] = &[
    ("forwarder/leg.rs", "host", "the local UDP port a media forwarder leg bound (`adv.host.port()`)"),
    ("node/ws_client.rs", "url", "the relay this client dials; relay URLs are logged by design"),
];
/// Header names that carry pass material.
const FORBIDDEN_TEXT: &[&str] = &["Hbp-Pass", "Hbp-Sig", "Hbp-Nonce", "hbp-pass", "hbp-sig"];
/// Files where every blob, pass and node lives: their log lines may format only these.
const STORAGE_FILES: &[&str] = &[
    "node/blob.rs",
    "node/blob_ref.rs",
    "node/blob_fill.rs",
    "node/blob_stream.rs",
    "node/blob_send.rs",
    "node/blob_place.rs",
    "node/blob_pace.rs",
    "node/large_send.rs",
    "node/large_resume.rs",
    "storage/messages/large_sends.rs",
    "storage/messages/placements.rs",
    "node/hbp_client.rs",
    "node/hbp_auth.rs",
    "node/storage_nodes.rs",
    "node/node_connect.rs",
    "node/node_offer.rs",
    "node/node_offer_wire.rs",
    "node/node_addr.rs",
    "storage/node_store.rs",
    "api/storage_node.rs",
];
/// No `e` or `err`: a storage file's error is mapped to a kind (`HbpError`, a String the
/// transport made) and logged as `why`, so a reqwest error never reaches a log line.
/// `fid` is the self-certifying file id every file log line names, never a blob id.
const STORAGE_ALLOWED: &[&str] = &["why", "sender", "n", "count", "code", "status", "fid"];

/// The macro call as source text, spelled so no other scan of this file reads it as one.
const CALL: &str = concat!("hollow", "_log!(");

/// One `hollow_log!` call: the text of its string literals and the identifiers it
/// formats (inline captures and every identifier in its other arguments).
#[derive(Debug, Default, PartialEq)]
struct LogCall {
    line: usize,
    text: String,
    idents: Vec<String>,
    /// Inside a `map_err(|..| ..)`-style closure, whose argument is a raw error.
    in_err_closure: bool,
}

/// Whether the call at `at` sits inside the argument list of an `..._err(|..| ..)` closure.
fn in_err_closure(src: &str, at: usize) -> bool {
    let Some(open) = src[..at].rfind("_err(|").map(|i| i + "_err".len()) else { return false };
    let depth = src[open..at].bytes().fold(0i32, |d, b| match b {
        b'(' => d + 1,
        b')' => d - 1,
        _ => d,
    });
    depth > 0
}

fn log_calls(src: &str) -> Vec<LogCall> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = src[from..].find(CALL).map(|i| i + from) {
        from = at + CALL.len();
        // Inside a string literal (a scanner of its own), not a call.
        if src[..at].ends_with('"') || src[..at].ends_with("r#\"") {
            continue;
        }
        let line_start = src[..at].rfind('\n').map_or(0, |i| i + 1);
        if src[line_start..at].trim_start().starts_with("//") || src[line_start..at].contains("macro_rules") {
            continue;
        }
        let mut call = LogCall { line: src[..at].matches('\n').count() + 1, in_err_closure: in_err_closure(src, at), ..Default::default() };
        let (mut i, mut depth, mut code) = (from, 1usize, String::new());
        while i < b.len() && depth > 0 {
            match b[i] {
                b'"' => {
                    let mut lit = String::new();
                    i += 1;
                    while i < b.len() && b[i] != b'"' {
                        if b[i] == b'\\' {
                            i += 1;
                        }
                        if let Some(c) = b.get(i) {
                            lit.push(*c as char);
                        }
                        i += 1;
                    }
                    call.idents.extend(captures(&lit));
                    call.text.push_str(&lit);
                    code.push(' ');
                }
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    code.push(b[i] as char);
                }
                b')' | b']' | b'}' => {
                    depth -= 1;
                    code.push(b[i] as char);
                }
                c => code.push(c as char),
            }
            i += 1;
        }
        call.idents.extend(idents(&code));
        out.push(call);
    }
    out
}

/// Names a format string captures inline: `{name}`, `{name:?}`, never `{{`.
fn captures(lit: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = lit;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if let Some(r) = rest.strip_prefix('{') {
            rest = r;
            continue;
        }
        let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        if !name.is_empty() && !name.chars().all(|c| c.is_ascii_digit()) {
            out.push(name);
        }
    }
    out
}

fn idents(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in code.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphanumeric() || c == '_' {
            cur.push(c);
        } else if !cur.is_empty() {
            if !cur.chars().next().is_some_and(|f| f.is_ascii_digit()) {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        }
    }
    out
}

/// Why a call breaks the rule, if it does.
fn offence(rel: &str, call: &LogCall) -> Option<String> {
    let allowed_here = |i: &str| ALLOWED_ELSEWHERE.iter().any(|(f, name, _)| *f == rel && *name == i);
    if let Some(bad) = call.idents.iter().find(|i| FORBIDDEN.contains(&i.as_str()) && !allowed_here(i)) {
        return Some(format!("formats `{bad}`"));
    }
    if let Some(bad) = FORBIDDEN_TEXT.iter().find(|t| call.text.contains(*t)) {
        return Some(format!("names `{bad}`"));
    }
    // Any id spelled out in hex (`m.id.hex()`, `blob_id.hex()`): a blob's, or one like it.
    if let Some(w) = call.idents.windows(2).find(|w| (w[0] == "id" || w[0].ends_with("_id")) && w[1] == "hex") {
        return Some(format!("formats `{}.hex`", w[0]));
    }
    if STORAGE_FILES.contains(&rel) {
        if let Some(bad) = call.idents.iter().find(|i| !STORAGE_ALLOWED.contains(&i.as_str())) {
            return Some(format!("formats `{bad}` in a storage file"));
        }
        if call.in_err_closure {
            return Some("logs inside an error closure in a storage file".into());
        }
    }
    None
}

fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src").flatten() {
        let p = entry.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

/// Plan section 11, R-SN-11: a blob id, pass material or node endpoint never reaches a
/// log line. Every `hollow_log!` in the crate is read; one that formats an identifier
/// naming them fails the build, and in the storage files only counts, error kinds and
/// sender ids may be formatted at all.
#[test]
fn logs_name_no_blob_id_pass_or_endpoint() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut offenders = Vec::new();
    let mut seen = 0;
    for p in files {
        let rel = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        if rel == "node/hbp_client_scan.rs" {
            continue;
        }
        let src = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
        for call in log_calls(&src) {
            seen += 1;
            if let Some(why) = offence(&rel, &call) {
                offenders.push(format!("{rel}:{} {why}", call.line));
            }
        }
    }
    assert!(seen > 1000, "the scan found the crate's log lines ({seen})");
    assert!(offenders.is_empty(), "log lines that may name a blob, a pass or a node: {offenders:#?}");
}

/// The scanner itself catches each way a line could leak.
#[test]
fn the_log_scan_catches_every_form() {
    let leaks = [
        ("node/x.rs", r#"LOG("fetched {blob_id} ok");"#),
        ("node/x.rs", r#"LOG("fetched {} ok", id.blob_id);"#),
        ("node/x.rs", r#"LOG("node at {}", target.addr.endpoint);"#),
        ("node/x.rs", "LOG(\n    \"node {:?}\",\n    node_key\n);"),
        ("node/x.rs", r#"LOG("sent Hbp-Pass header");"#),
        ("node/x.rs", r#"LOG("{:?}", BlobRef::default());"#),
        ("node/hbp_client.rs", r#"LOG("read {} bytes from {}", n, url);"#),
        ("node/storage_nodes.rs", r#"LOG("push to {node} failed: {e}");"#),
        // The reviewer's four (e16-s4 review, finding 3).
        ("node/hbp_client.rs", r#"resp.send().await.map_err(|e| { LOG("[HOLLOW-NODE] send failed: {e}"); transport_err(e) })"#),
        ("node/hbp_client.rs", r#"resp.send().await.map_err(|why| { LOG("[HOLLOW-NODE] send failed: {why}"); transport_err(why) })"#),
        // A match arm over a reqwest result: only the no-`e` rule sees it.
        ("node/hbp_client.rs", r#"Err(e) => LOG("[HOLLOW-NODE] a read failed: {e}"),"#),
        ("node/history_fill.rs", r#"LOG("[HOLLOW-NODE] fetched blob {} from a node", m.id.hex());"#),
        ("node/history_fill.rs", r#"LOG("[HOLLOW-NODE] GET {url} failed");"#),
        ("node/history_fill.rs", r#"LOG("[HOLLOW-NODE] fetch failed: {}", reqwest::Error::to_string(&e));"#),
        ("node/history_fill.rs", r#"LOG("[HOLLOW-NODE] at {}", parsed.host);"#),
        ("node/history_fill.rs", r#"LOG("[HOLLOW-NODE] blob {}", blob_id.hex());"#),
        ("forwarder/leg.rs", r#"LOG("dialling {url}");"#),
    ];
    for (rel, src) in leaks {
        let src = src.replace("LOG(", CALL);
        let calls = log_calls(&src);
        assert_eq!(calls.len(), 1, "{src}");
        assert!(offence(rel, &calls[0]).is_some(), "{rel}: {src} must be caught");
    }
    let fine = [
        ("node/x.rs", r#"LOG("[HOLLOW-LINK] Pushing snapshot ({} bytes) to {target_peer}", blob.len());"#),
        ("node/storage_nodes.rs", r#"LOG("[HOLLOW-NODE] A roster push to a storage node failed: {why}");"#),
        ("forwarder/leg.rs", r#"LOG("[HOLLOW-FWD] ingest leg up (udp :{})", adv.host.port());"#),
        ("node/x.rs", r#"LOG("[HOLLOW-SYNC] {} rows", hex::encode(&peer_id));"#),
        ("node/x.rs", r#"// LOG("{blob_id}");"#),
        ("node/x.rs", r#"LOG("literal {{blob_id}} braces");"#),
    ];
    for (rel, src) in fine {
        let src = src.replace("LOG(", CALL);
        assert!(log_calls(&src).iter().all(|c| offence(rel, c).is_none()), "{rel}: {src} is fine");
    }
    // `{:?}` of a variable the scan cannot type (`trying node {:?}", target`) is closed by
    // the types: what carries an endpoint, a key, an upload id or a pass prints none.
    let addr = NodeAddr { key: "ab".repeat(32), endpoint: "https://node.example.net:8443/".into() };
    let req = storage_nodes::status_request(&addr, &[7; 16], false);
    let seen = crate::storage::messages::node_store::SeenNode { endpoint: addr.endpoint.clone(), key: addr.key.clone(), ..Default::default() };
    let printed = [
        format!("{:?}", NodeTarget { addr: addr.clone(), own: false }),
        format!("{addr:?}"),
        format!("{:?}", Multipart { upload: "cd".repeat(16), part_size: CHUNK_CIPHER, parts: 2 }),
        format!("{req:?}"),
        format!("{seen:?}"),
    ];
    for p in printed {
        assert!(!p.contains("node.example") && !p.contains("abab") && !p.contains("cdcd") && !p.contains("c=07"), "{p}");
    }
}

/// RFC 7233 4.2: one satisfied range, `a <= b < len`, decimals in one spelling.
#[test]
fn content_range_takes_one_exact_spelling() {
    assert_eq!(parse_content_range("bytes 0-0/1"), Some((0, 0, 1)));
    assert_eq!(parse_content_range("bytes 1048592-2097183/3145776"), Some((1_048_592, 2_097_183, 3_145_776)));
    for bad in [
        "bytes */100",
        "bytes 5-3/10",
        "bytes 0-10/10",
        "bytes 00-9/10",
        "bytes 0-09/10",
        "bytes 0-9/010",
        "bytes +0-9/10",
        "bytes 0-9/*",
        "bytes  0-9/10",
        "bytes 0 -9/10",
        "items 0-9/10",
        "bytes=0-9/10",
        "bytes 0-9",
        "bytes -9/10",
        "bytes 0-/10",
        "bytes 0-9/10,0-1/10",
        "bytes 0-99999999999999999999999/100000000000000000000000",
        "",
    ] {
        assert_eq!(parse_content_range(bad), None, "{bad:?}");
    }
}

/// Q7: a friend's node name resolves to public addresses only, all of them; our own
/// node may be on the home network.
#[test]
fn a_friend_node_name_must_resolve_only_to_public_addresses() {
    let public: IpAddr = "93.184.216.34".parse().unwrap();
    for private in ["127.0.0.1", "10.0.0.7", "100.64.1.1", "192.168.1.2", "169.254.169.254", "::1", "fd00::1", "::ffff:10.0.0.1"] {
        let ip: IpAddr = private.parse().unwrap();
        assert_eq!(judge_addrs(vec![public, ip], true), Err(HbpError::Refused(HOME)), "{private} mixed in");
        assert_eq!(judge_addrs(vec![ip], true), Err(HbpError::Refused(HOME)), "{private}");
        assert_eq!(judge_addrs(vec![ip], false), Ok(vec![ip]), "{private} for our own node");
    }
    assert_eq!(judge_addrs(vec![public], true), Ok(vec![public]));
    assert_eq!(judge_addrs(Vec::new(), false), Err(HbpError::Unreachable("name")));
    let many: Vec<IpAddr> = (1..=40u8).map(|n| IpAddr::from([93, 184, 216, n])).collect();
    assert_eq!(judge_addrs(many, true).unwrap().len(), MAX_ADDRS);
    // Every answer is judged before the cap: a private one past it still refuses the name.
    let mut sixteen: Vec<IpAddr> = (1..=MAX_ADDRS as u8).map(|n| IpAddr::from([93, 184, 216, n])).collect();
    sixteen.push("10.0.0.7".parse().unwrap());
    assert_eq!(judge_addrs(sixteen.clone(), true), Err(HbpError::Refused(HOME)), "a private 17th answer");
    assert_eq!(judge_addrs(sixteen, false).unwrap().len(), MAX_ADDRS, "our own node keeps the first 16");
    // A repeated answer anywhere is kept once.
    let repeated = vec![public, "93.184.216.35".parse().unwrap(), public];
    assert_eq!(judge_addrs(repeated, true), Ok(vec![public, "93.184.216.35".parse().unwrap()]));
}

/// What a range keeps of each chunk, and what a failed read reports as delivered.
#[test]
fn a_span_keeps_exactly_its_bytes() {
    let geo = Geometry::exact(3 * CHUNK_PLAIN + 10).unwrap();
    let span = geo.span(CHUNK_PLAIN - 5, 2 * CHUNK_PLAIN + 7).unwrap();
    let full = vec![7u8; CHUNK_PLAIN as usize];
    assert_eq!(keep_of(&span, 0, &full).len(), 5);
    assert_eq!(keep_of(&span, 1, &full).len(), CHUNK_PLAIN as usize);
    assert_eq!(keep_of(&span, 2, &full).len(), 7);
    assert_eq!(keep_of(&span, 3, &full).len(), 0);
    assert_eq!(delivered_before(&span, 0), 0);
    assert_eq!(delivered_before(&span, 1), 5);
    assert_eq!(delivered_before(&span, 2), 5 + CHUNK_PLAIN);
    assert_eq!(delivered_before(&span, 3), span.len);
}

/// Every error text names no endpoint, key or blob id (they reach `hollow_log!`).
#[test]
fn error_texts_name_nothing_of_the_node() {
    let all = [
        HbpError::Refused("address"),
        HbpError::Unreachable("timeout"),
        HbpError::Gone,
        HbpError::WrongBytes(BlobError::ChunkHash),
        HbpError::BadRef(BlobError::KeyMismatch),
        HbpError::BadStatus,
        HbpError::KeyChanged,
        HbpError::Denied { status: 403, code: "not_counted".into() },
        HbpError::BadAnswer("too large"),
    ];
    for e in all {
        let t = e.to_string();
        let host = t.split_whitespace().any(|w| w.trim_end_matches('.').contains('.'));
        assert!(!t.contains("http") && !t.contains("/b/") && !host, "{t}");
    }
    assert_eq!(error_code(br#"{"error":"not_counted"}"#), "not_counted");
    assert_eq!(error_code(br#"{"error":"https://evil.example/x"}"#), "?");
    assert_eq!(error_code(b"<html>"), "?");
    assert!(HbpError::Denied { status: 403, code: "not_counted".into() }.revoked());
    assert!(!HbpError::Denied { status: 429, code: "daily_bytes".into() }.revoked());
}
