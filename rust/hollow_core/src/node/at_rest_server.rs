//! Loopback HTTP server for at-rest media (issue 78).
//!
//! fvp/mdk and audioplayers can only take a URL, so encrypted attachments are
//! served from `127.0.0.1` and decrypted per range on the way out. Confined to
//! the data root and gated on a per-process random token, because any local
//! program can reach a loopback port.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use super::at_rest;

const MAX_HEAD_BYTES: usize = 8 * 1024;
const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_CONNECTIONS: usize = 64;
const STREAM_PIECE: usize = 1024 * 1024;
/// How long a fill request waits for the first chunk of its range, and for each later chunk,
/// before the connection is cut so the player reconnects with a Range (never a 503: AVPlayer
/// fails an item whose first request gets one). Measured Nov 22 (S6 finding 4): AVPlayer and
/// ExoPlayer both played through holds of 20 s and reconnected after cuts; holding stalls less.
pub(crate) const FILL_HEAD_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 1 } else { 19 });
pub(crate) const FILL_CHUNK_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 1 } else { 19 });
const FILL_ROUTE: &str = "~fill/";
const RENAME_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The data-root folders whose files are content (HOL-SEC-254). The token rides
/// every URL a player is handed, so nothing else under the root (identity,
/// database, logs, profiles.json, temp but an open archive view) is ever served. Of a phone's
/// kept picks only the ringtone plays; a kept archive (whole conversations) never leaves. Not
/// shares/: Hollow Share is gone (HOL-SEC-270), its folder is erased at every start and
/// nothing writes it.
const CONTENT_FOLDERS: [&str; 4] = ["files", "audio_cache", "vault_cache", "kept/ringtone"];

/// The content folder `rel` (relative to the data root) lies in, or `None`.
/// A dot-named file inside a folder is that folder's content (a file a sender named so)
/// and plays; only the exact in-flight shapes of `in_flight_name` are refused.
fn content_folder(rel: &Path) -> Option<PathBuf> {
    if !matches!(rel.components().next(), Some(Component::Normal(_))) {
        return None;
    }
    match CONTENT_FOLDERS.into_iter().find(|f| rel.starts_with(f)) {
        Some(folder) => Some(PathBuf::from(folder)),
        None => open_archive_view(rel),
    }
}

/// `temp/<view>` for a file directly in an imported archive's view folder while a
/// viewer load holds it: its attachments are content, sealed there for as long as the
/// viewer is open. Never the rest of temp/ (plaintext staging), never a closed view.
fn open_archive_view(rel: &Path) -> Option<PathBuf> {
    let mut parts = rel.components();
    let (Some(Component::Normal(temp)), Some(Component::Normal(view)), Some(Component::Normal(_)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let view = view.to_str()?;
    let open = temp == "temp"
        && crate::archive::loader::is_view_name(view)
        && at_rest::is_held_in_temp(view);
    open.then(|| Path::new("temp").join(view))
}

fn server_slot() -> &'static Mutex<Option<(u16, String)>> {
    static SLOT: OnceLock<Mutex<Option<(u16, String)>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// A `http://127.0.0.1:…` URL a media player can open for `path`. Starts the
/// server on first use.
pub fn media_url(path: &Path) -> Result<String, String> {
    let root = canonical_root()?;
    let full = std::fs::canonicalize(path).map_err(|e| format!("Failed to resolve path: {e}"))?;
    let rel = full
        .strip_prefix(&root)
        .map_err(|_| "Media must live under the Hollow data folder".to_string())?;
    if content_folder(rel).is_none() {
        return Err("Media must live in a Hollow content folder".to_string());
    }
    let rel = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/");

    let (port, token) = ensure_started()?;
    Ok(format!("http://127.0.0.1:{port}/{token}/{}", percent_encode(&rel)))
}

/// The loopback URL of a storage-node fill stream (`blob_stream`). The extension only picks
/// the player's demuxer; the entry's own extension sets Content-Type.
pub(crate) fn fill_url(stream_id: &str, ext: &str) -> Result<String, String> {
    let (port, token) = ensure_started()?;
    let ext: String = ext.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    Ok(format!("http://127.0.0.1:{port}/{token}/{FILL_ROUTE}{stream_id}.{ext}"))
}

fn canonical_root() -> Result<PathBuf, String> {
    let dir = crate::identity::data_dir()?;
    std::fs::canonicalize(&dir).map_err(|e| format!("Failed to resolve data folder: {e}"))
}

fn ensure_started() -> Result<(u16, String), String> {
    let mut slot = server_slot().lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    if let Some(existing) = slot.as_ref() {
        return Ok(existing.clone());
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("RNG failed: {e}"))?;
    let token = hex::encode(raw);

    let rt = crate::api::network::get_runtime();
    let listener = rt
        .block_on(async { TcpListener::bind(("127.0.0.1", 0)).await })
        .map_err(|e| format!("Failed to start the local media server: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read the local media port: {e}"))?
        .port();

    let token_for_task = token.clone();
    rt.spawn(async move { accept_loop(listener, token_for_task).await });
    *slot = Some((port, token.clone()));
    Ok((port, token))
}

async fn accept_loop(listener: TcpListener, token: String) {
    let permits = std::sync::Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        // The permit is taken BEFORE accept so an over-limit client waits in the
        // backlog instead of being accepted and starved.
        let Ok(permit) = permits.clone().acquire_owned().await else { return };
        let Ok((stream, _)) = listener.accept().await else { continue };
        let token = token.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = serve_connection(stream, &token).await;
        });
    }
}

async fn serve_connection(mut stream: TcpStream, token: &str) -> std::io::Result<()> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    loop {
        let Some(head) = read_head(&mut stream, &mut buf).await? else { return Ok(()) };
        let Some(req) = parse_request(&head) else {
            return Ok(());
        };
        let keep = !req.close;
        respond(&mut stream, &req, token, keep).await?;
        if !keep {
            return Ok(());
        }
    }
}

/// Read one request head. `None` means the peer closed, the head overran the cap
/// or the socket went idle; every one of those ends the connection.
async fn read_head(stream: &mut TcpStream, buf: &mut Vec<u8>) -> std::io::Result<Option<Vec<u8>>> {
    loop {
        if let Some(at) = find_head_end(buf) {
            let head = buf[..at].to_vec();
            buf.drain(..at + 4);
            return Ok(Some(head));
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Ok(None);
        }
        let mut chunk = [0u8; 1024];
        let n = match tokio::time::timeout(IDLE_TIMEOUT, stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Err(_) => return Ok(None),
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(e),
        };
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

struct Request {
    head_only: bool,
    target: String,
    range: Option<String>,
    close: bool,
}

fn parse_request(head: &[u8]) -> Option<Request> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let mut parts = lines.next()?.split(' ');
    let method = parts.next()?;
    let target = parts.next()?.to_string();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let head_only = match method {
        "GET" => false,
        "HEAD" => true,
        _ => return None,
    };
    let mut range = None;
    let mut close = version == "HTTP/1.0";
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        match name.trim().to_ascii_lowercase().as_str() {
            "range" => range = Some(value.trim().to_string()),
            "connection" => close = value.trim().eq_ignore_ascii_case("close"),
            _ => {}
        }
    }
    Some(Request { head_only, target, range, close })
}

async fn respond(
    stream: &mut TcpStream,
    req: &Request,
    token: &str,
    keep: bool,
) -> std::io::Result<()> {
    match fill_route(&req.target, token) {
        FillRoute::NotFill => {}
        FillRoute::Refused => return write_status(stream, 404, "Not Found", keep).await,
        FillRoute::Stream(e) => return respond_fill(stream, req, &e, keep).await,
    }
    let Some(path) = resolve(&req.target, token) else {
        return write_status(stream, 404, "Not Found", keep).await;
    };
    // Playing: the media budget leaves this file alone while a response is open, and each
    // request keeps its view fresh (S10).
    let _serving = crate::node::media_budget::serving(&path);
    crate::node::media_budget::note_view(&path);
    let Ok(total) = at_rest::plaintext_len(&path) else {
        return write_status(stream, 404, "Not Found", keep).await;
    };

    let (start, end, partial) = match req.range.as_deref() {
        None => (0u64, total.saturating_sub(1), false),
        Some(spec) => match parse_range(spec, total) {
            Some(r) => (r.0, r.1, true),
            None => return write_status(stream, 416, "Range Not Satisfiable", keep).await,
        },
    };
    if total == 0 {
        return write_status(stream, 200, "OK", keep).await;
    }
    let len = end - start + 1;

    let mut head = String::new();
    if partial {
        head.push_str("HTTP/1.1 206 Partial Content\r\n");
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    } else {
        head.push_str("HTTP/1.1 200 OK\r\n");
    }
    head.push_str(&format!("Content-Type: {}\r\n", content_type(&path)));
    head.push_str(&format!("Content-Length: {len}\r\n"));
    head.push_str("Accept-Ranges: bytes\r\n");
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str(if keep { "Connection: keep-alive\r\n\r\n" } else { "Connection: close\r\n\r\n" });
    stream.write_all(head.as_bytes()).await?;
    if req.head_only {
        return stream.flush().await;
    }

    // A failure here lands AFTER a Content-Length the client is already counting
    // against, so the connection has to die rather than let the next request head be
    // read against a half-sent body.
    let mut at = start;
    while at <= end {
        let take = ((end - at + 1) as usize).min(STREAM_PIECE);
        let p = path.clone();
        let bytes = match tokio::task::spawn_blocking(move || at_rest::read_range(&p, at, take)).await
        {
            Ok(Ok(b)) if !b.is_empty() => b,
            _ => return Err(std::io::Error::other("at-rest read failed mid-body")),
        };
        stream.write_all(&bytes).await?;
        at += bytes.len() as u64;
    }
    stream.flush().await
}

async fn write_status(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    keep: bool,
) -> std::io::Result<()> {
    let conn = if keep { "keep-alive" } else { "close" };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: {conn}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await?;
    stream.flush().await
}

/// `/{token}/{rel}` to an absolute path, or `None` for a bad token or anything
/// that does not resolve inside the content folder `rel` names, links followed.
fn resolve(target: &str, token: &str) -> Option<PathBuf> {
    let target = target.split(['?', '#']).next().unwrap_or(target);
    let rest = target.strip_prefix('/')?;
    let (given, rel) = rest.split_once('/')?;
    if !constant_time_eq(given.as_bytes(), token.as_bytes()) {
        return None;
    }
    let rel = percent_decode(rel)?;
    let relp = PathBuf::from(rel.replace('\\', "/"));
    if relp.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let folder = content_folder(&relp)?;
    let root = canonical_root().ok()?;
    let full = std::fs::canonicalize(root.join(relp)).ok()?;
    let resolved = full.strip_prefix(&root).ok()?;
    // Windows opens a folder as a file of length 0, so only regular files pass.
    if !full.is_file() || holds_in_flight(resolved) {
        return None;
    }
    (content_folder(resolved).as_ref() == Some(&folder)).then_some(full)
}

/// A storage-node partial or a transfer temp, which the path route never serves: a partial
/// only through its fill stream (verified chunks, revocation honoured), a temp not at all.
/// Only these exact shapes: any other dot-named file is a user's file and plays.
pub(crate) fn in_flight_name(name: &str) -> bool {
    const TEMPS: [&str; 4] = [".stream_send_", ".stream_shard_", ".ws_recv_", ".send_"];
    super::blob_fill::is_partial_name(name) || (TEMPS.iter().any(|t| name.starts_with(t)) && name.ends_with(".tmp"))
}

/// Any component of `rel` (the path as resolved, links followed) is an in-flight name.
fn holds_in_flight(rel: &Path) -> bool {
    rel.components().any(|c| in_flight_name(&c.as_os_str().to_string_lossy()))
}

enum FillRoute {
    NotFill,
    Refused,
    Stream(std::sync::Arc<super::blob_stream::FillStream>),
}

/// `/{token}/~fill/{id}.{ext}`: the token compared in constant time first, then a live or
/// completed entry by its random id. Any other `~fill/` form is refused.
fn fill_route(target: &str, token: &str) -> FillRoute {
    let target = target.split(['?', '#']).next().unwrap_or(target);
    let Some((given, rel)) = target.strip_prefix('/').and_then(|r| r.split_once('/')) else {
        return FillRoute::NotFill;
    };
    let Some(name) = rel.strip_prefix(FILL_ROUTE) else { return FillRoute::NotFill };
    if !constant_time_eq(given.as_bytes(), token.as_bytes()) {
        return FillRoute::Refused;
    }
    let id = name.split_once('.').map_or(name, |(id, _)| id);
    let shaped = id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    match shaped.then(|| super::blob_stream::by_id(id)).flatten() {
        Some(e) => FillRoute::Stream(e),
        None => FillRoute::Refused,
    }
}

/// Serve a fill stream: only chunks the fill marked present, waiting a bounded time for a
/// missing one; past the wait, or once the entry is revoked, the connection ends.
async fn respond_fill(
    stream: &mut TcpStream,
    req: &Request,
    e: &super::blob_stream::FillStream,
    keep: bool,
) -> std::io::Result<()> {
    use super::blob_stream::{Wait, CHUNK};
    e.touch();
    let total = e.size;
    let (start, end, partial) = match req.range.as_deref() {
        None => (0u64, total.saturating_sub(1), false),
        Some(spec) => match parse_range(spec, total) {
            Some(r) => (r.0, r.1, true),
            None => return write_status(stream, 416, "Range Not Satisfiable", keep).await,
        },
    };
    if total == 0 {
        return write_status(stream, 404, "Not Found", keep).await;
    }
    match e.wait_present((start / CHUNK) as u32, FILL_HEAD_WAIT).await {
        Wait::Ready => {}
        Wait::Gone => return write_status(stream, 404, "Not Found", keep).await,
        Wait::Timeout => return Err(std::io::Error::other("fill head chunk not here yet")),
    }
    let len = end - start + 1;
    let mut head = String::new();
    if partial {
        head.push_str("HTTP/1.1 206 Partial Content\r\n");
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    } else {
        head.push_str("HTTP/1.1 200 OK\r\n");
    }
    head.push_str(&format!("Content-Type: {}\r\n", content_type(Path::new(&format!("x.{}", e.ext())))));
    head.push_str(&format!("Content-Length: {len}\r\n"));
    head.push_str("Accept-Ranges: bytes\r\n");
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str(if keep { "Connection: keep-alive\r\n\r\n" } else { "Connection: close\r\n\r\n" });
    stream.write_all(head.as_bytes()).await?;
    if req.head_only {
        return stream.flush().await;
    }
    let mut at = start;
    while at <= end {
        let chunk = (at / CHUNK) as u32;
        if e.wait_present(chunk, FILL_CHUNK_WAIT).await != Wait::Ready {
            return Err(std::io::Error::other("fill chunk not here in time"));
        }
        let chunk_end = (u64::from(chunk) + 1) * CHUNK - 1;
        let take = ((end.min(chunk_end) - at + 1) as usize).min(STREAM_PIECE);
        let bytes = read_fill_piece(e, at, take).await?;
        e.touch();
        stream.write_all(&bytes).await?;
        at += bytes.len() as u64;
    }
    stream.flush().await
}

/// One piece of a present chunk. A read that races the rename to the final file waits briefly
/// for the entry to move and reads its new path once.
async fn read_fill_piece(e: &super::blob_stream::FillStream, at: u64, take: usize) -> std::io::Result<Vec<u8>> {
    async fn read(p: PathBuf, at: u64, take: usize) -> Option<Vec<u8>> {
        match tokio::task::spawn_blocking(move || at_rest::read_range(&p, at, take)).await {
            Ok(Ok(b)) if b.len() == take => Some(b),
            _ => None,
        }
    }
    let first = e.path();
    if let Some(b) = read(first.clone(), at, take).await {
        return Ok(b);
    }
    e.wait_moved(&first, RENAME_GRACE).await;
    let now = e.path();
    if now == first || e.state() == super::blob_stream::State::Revoked {
        return Err(std::io::Error::other("fill read failed"));
    }
    read(now, at, take).await.ok_or_else(|| std::io::Error::other("fill read failed"))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// One range only. `bytes=a-b`, `bytes=a-`, `bytes=-n`; anything else is 416.
fn parse_range(spec: &str, total: u64) -> Option<(u64, u64)> {
    let body = spec.strip_prefix("bytes=")?;
    if body.contains(',') || total == 0 {
        return None;
    }
    let (from, to) = body.split_once('-')?;
    let (start, end) = if from.is_empty() {
        let n: u64 = to.trim().parse().ok()?;
        if n == 0 {
            return None;
        }
        (total.saturating_sub(n), total - 1)
    } else {
        let start: u64 = from.trim().parse().ok()?;
        let end = if to.trim().is_empty() {
            total - 1
        } else {
            to.trim().parse::<u64>().ok()?.min(total - 1)
        };
        (start, end)
    };
    (start <= end && start < total).then_some((start, end))
}

fn content_type(path: &Path) -> &'static str {
    static TYPES: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let map = TYPES.get_or_init(|| {
        HashMap::from([
            ("mp4", "video/mp4"),
            ("m4v", "video/mp4"),
            ("webm", "video/webm"),
            ("mkv", "video/x-matroska"),
            ("mov", "video/quicktime"),
            ("ogg", "audio/ogg"),
            ("oga", "audio/ogg"),
            ("opus", "audio/ogg"),
            ("wav", "audio/wav"),
            ("mp3", "audio/mpeg"),
            ("m4a", "audio/mp4"),
            ("aac", "audio/aac"),
            ("flac", "audio/flac"),
            ("webp", "image/webp"),
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
            ("jpeg", "image/jpeg"),
            ("gif", "image/gif"),
        ])
    });
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .and_then(|e| map.get(e.as_str()).copied())
        .unwrap_or("application/octet-stream")
}

fn percent_encode(rel: &str) -> String {
    let mut out = String::with_capacity(rel.len());
    for b in rel.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> Option<String> {
    let raw = s.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    fn http(port: u16, req: &str) -> (String, Vec<u8>) {
        let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        sock.write_all(req.as_bytes()).expect("send");
        let mut reader = BufReader::new(sock);
        read_one(&mut reader, req.starts_with("HEAD "))
    }

    /// A HEAD response announces the length it WOULD send and sends no body, so
    /// the caller says which it asked for.
    fn read_one(
        reader: &mut BufReader<std::net::TcpStream>,
        head_only: bool,
    ) -> (String, Vec<u8>) {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).expect("read head") == 0 {
                break;
            }
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; if head_only { 0 } else { len }];
        if !body.is_empty() {
            reader.read_exact(&mut body).expect("read body");
        }
        (head, body)
    }

    /// S10: the media budget leaves a file alone while a response streams it, and each
    /// request keeps its view fresh.
    #[test]
    fn s10_server_marks_path_in_use_while_serving() {
        use crate::node::media_budget::{in_use_for_test, viewed_for_test, MediaKey};
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"5c".repeat(32)).expect("ring");
        let media = dir.path().join("files").join("clip0011.mp4");
        at_rest::write_all(&media, &vec![7u8; 24 << 20]).expect("write");
        let key = MediaKey::File("clip0011".into());

        let url = media_url(&media).expect("url");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback only");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        sock.write_all(format!("GET /{path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).expect("send");
        let mut first = [0u8; 64];
        sock.read_exact(&mut first).expect("the response starts");
        // The body is far larger than the socket buffers, so the response stays open.
        assert!(in_use_for_test(dir.path()).contains(&key), "a file being played is not in use");
        assert!(viewed_for_test(dir.path(), &key), "playing a file stamps its view");
        drop(sock);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while in_use_for_test(dir.path()).contains(&key) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(!in_use_for_test(dir.path()).contains(&key), "a finished response still pins the file");
        crate::node::media_budget::forget_all();
    }

    #[test]
    fn at_rest_server_range_semantics() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"5c".repeat(32)).expect("ring");

        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let media = dir.path().join("files").join("clip.mp4");
        at_rest::write_all(&media, &data).expect("write");

        let url = media_url(&media).expect("url");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback only");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let token = path.split('/').next().expect("token").to_string();

        let (head, body) = http(port, &format!("GET /{path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(head.contains("Content-Type: video/mp4"), "{head}");
        assert!(head.contains("Accept-Ranges: bytes"), "{head}");
        assert_eq!(body, data, "a plain GET returns the decrypted file");

        let (head, body) = http(port, &format!("HEAD /{path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        assert!(head.contains("Content-Length: 300000"), "{head}");
        assert!(body.is_empty(), "HEAD carries no body");

        let (head, body) = http(
            port,
            &format!("GET /{path} HTTP/1.1\r\nHost: x\r\nRange: bytes=100-199\r\nConnection: close\r\n\r\n"),
        );
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert!(head.contains("Content-Range: bytes 100-199/300000"), "{head}");
        assert_eq!(body, data[100..200]);

        let (head, body) = http(
            port,
            &format!("GET /{path} HTTP/1.1\r\nHost: x\r\nRange: bytes=-50\r\nConnection: close\r\n\r\n"),
        );
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert_eq!(body, &data[data.len() - 50..]);

        let (head, _) = http(
            port,
            &format!("GET /{path} HTTP/1.1\r\nHost: x\r\nRange: bytes=0-10,20-30\r\nConnection: close\r\n\r\n"),
        );
        assert!(head.starts_with("HTTP/1.1 416"), "multiple ranges are refused: {head}");

        let (head, _) = http(
            port,
            &format!("GET /{token}/..%2F..%2Fsecret.txt HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
        );
        assert!(head.starts_with("HTTP/1.1 404"), "traversal must 404: {head}");

        let (head, _) = http(
            port,
            &format!("GET /{}/files/clip.mp4 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n", "0".repeat(64)),
        );
        assert!(head.starts_with("HTTP/1.1 404"), "a wrong token must 404: {head}");

        let sock = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let mut reader = BufReader::new(sock);
        reader
            .get_mut()
            .write_all(format!("HEAD /{path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
            .expect("send");
        let (h1, _) = read_one(&mut reader, true);
        reader
            .get_mut()
            .write_all(format!("HEAD /{path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes())
            .expect("send second");
        let (h2, _) = read_one(&mut reader, true);
        assert!(h1.starts_with("HTTP/1.1 200") && h2.starts_with("HTTP/1.1 200"), "{h1}{h2}");

        // A body that fails mid-stream must close the connection: the client is
        // already counting bytes against a Content-Length it can never reach, and a
        // kept-alive socket would read its next request head out of the shortfall.
        let mut raw = std::fs::read(&media).expect("raw");
        let len = raw.len();
        raw[len - 1] ^= 0x55;
        std::fs::write(&media, &raw).expect("tamper");

        let sock = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let mut reader = BufReader::new(sock);
        reader
            .get_mut()
            .write_all(format!("GET /{path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
            .expect("send");
        let mut head = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).expect("read head") == 0 || line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        assert!(head.contains("Content-Length: 300000"), "{head}");
        let mut body = Vec::new();
        reader.read_to_end(&mut body).expect("read what arrives");
        assert!(
            body.len() < 300_000,
            "the server must cut the connection short, got a full body of {} bytes",
            body.len(),
        );
    }

    fn status_of(port: u16, target: &str) -> String {
        let (head, _) = http(port, &format!("GET {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        head.lines().next().unwrap_or_default().to_string()
    }

    /// HOL-SEC-254: the token rides every URL a media player is handed, so it may
    /// only ever open content, never the identity, database, logs or profiles.json
    /// beside it at the data root.
    #[test]
    fn at_rest_server_serves_only_content_folders() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"5d".repeat(32)).expect("ring");

        let root = dir.path();
        for folder in CONTENT_FOLDERS {
            at_rest::write_all(&root.join(folder).join("clip.mp4"), b"content").expect("content");
        }
        std::fs::write(root.join("files").join("legacy.ogg"), b"old plaintext").expect("legacy");
        std::fs::write(root.join("profiles.json"), b"{\"secret\":1}").expect("profiles");
        std::fs::write(root.join("hollow_debug.log"), b"log").expect("log");
        std::fs::create_dir_all(root.join("logs")).expect("logs");
        std::fs::write(root.join("logs").join("x.mp4"), b"sibling").expect("sibling");
        std::fs::create_dir_all(root.join("temp")).expect("temp");
        std::fs::write(root.join("temp").join("voice.ogg"), b"staged").expect("staged");
        at_rest::write_all(&root.join("vault_cache").join(".clip.mp4"), b"dot-named content").expect("dot content");
        at_rest::write_all(&root.join("shares").join("clip.mp4"), b"an old share").expect("old share");

        let url = media_url(&root.join("files").join("clip.mp4")).expect("url");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback only");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let token = path.split('/').next().expect("token").to_string();

        for folder in CONTENT_FOLDERS {
            let s = status_of(port, &format!("/{token}/{folder}/clip.mp4"));
            assert!(s.starts_with("HTTP/1.1 200"), "{folder} is content and must be served: {s}");
        }
        let s = status_of(port, &format!("/{token}/files/legacy.ogg"));
        assert!(s.starts_with("HTTP/1.1 200"), "a plaintext file in a content folder still plays: {s}");
        let s = status_of(port, &format!("/{token}/vault_cache/.clip.mp4"));
        assert!(s.starts_with("HTTP/1.1 200"), "a file named with a leading dot still plays: {s}");

        let refused = [
            "profiles.json",
            "hollow_debug.log",
            "messages.db",
            "logs/x.mp4",
            "temp/voice.ogg",
            "files",
            "files/../profiles.json",
            "files%2F..%2Fprofiles.json",
            "files/%2e%2e/profiles.json",
            "files%5C..%5Cprofiles.json",
            "%2Fprofiles.json",
            "FILES/clip.mp4",
            "files_x/clip.mp4",
            // Hollow Share is gone (HOL-SEC-270): its folder is no content folder.
            "shares/clip.mp4",
        ];
        for rel in refused {
            let s = status_of(port, &format!("/{token}/{rel}"));
            assert!(s.starts_with("HTTP/1.1 404"), "{rel} must not be served: {s}");
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("profiles.json"), root.join("files").join("link.mp4"))
                .expect("symlink out");
            let s = status_of(port, &format!("/{token}/files/link.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a link out of files/ must not be served: {s}");
            std::os::unix::fs::symlink(root.join("logs"), root.join("audio_cache").join("logs"))
                .expect("dir symlink out");
            let s = status_of(port, &format!("/{token}/audio_cache/logs/x.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a linked folder out of audio_cache/ must not be served: {s}");
            std::os::unix::fs::symlink(root.join("files").join("clip.mp4"), root.join("vault_cache").join("hop.mp4"))
                .expect("symlink across");
            let s = status_of(port, &format!("/{token}/vault_cache/hop.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a link must stay inside the folder it names: {s}");
            std::os::unix::fs::symlink(root.join("files").join("clip.mp4"), root.join("logs").join("in.mp4"))
                .expect("symlink in");
            let s = status_of(port, &format!("/{token}/logs/in.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "the request itself must name a content folder: {s}");
        }

        // Each layer alone on Windows, through directory junctions (no privilege needed).
        #[cfg(windows)]
        {
            junction(&root.join("logs").join("inj"), &root.join("files"));
            let s = status_of(port, &format!("/{token}/logs/inj/clip.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "the request itself must name a content folder: {s}");
            junction(&root.join("vault_cache").join("hop"), &root.join("files"));
            let s = status_of(port, &format!("/{token}/vault_cache/hop/clip.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a junction must stay inside the folder it names: {s}");
            junction(&root.join("audio_cache").join("logs"), &root.join("logs"));
            let s = status_of(port, &format!("/{token}/audio_cache/logs/x.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a junction out of audio_cache/ must not be served: {s}");
            junction(&root.join("files").join("same"), &root.join("files"));
            let s = status_of(port, &format!("/{token}/files/same/clip.mp4"));
            assert!(s.starts_with("HTTP/1.1 200"), "a junction inside its own folder still plays: {s}");
        }

        let s = status_of(port, &format!("/{}/files/clip.mp4", "0".repeat(64)));
        assert!(s.starts_with("HTTP/1.1 404"), "a wrong token must 404: {s}");
        let s = status_of(port, &format!("/{}/files/clip.mp4", &token[..63]));
        assert!(s.starts_with("HTTP/1.1 404"), "a short token must 404: {s}");
    }

    /// The URL builder names only content too, so a caller holding a path outside
    /// the content folders gets an error it can fall back on, never a URL.
    #[test]
    fn media_url_names_only_content_folders() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"5e".repeat(32)).expect("ring");

        let root = dir.path();
        at_rest::write_all(&root.join("audio_cache").join("a.wav"), b"wave").expect("content");
        std::fs::write(root.join("profiles.json"), b"{}").expect("profiles");
        std::fs::create_dir_all(root.join("temp")).expect("temp");
        std::fs::write(root.join("temp").join("voice.ogg"), b"staged").expect("staged");

        assert!(media_url(&root.join("audio_cache").join("a.wav")).is_ok());
        assert!(media_url(&root.join("profiles.json")).is_err(), "a root file gets no URL");
        assert!(media_url(&root.join("temp").join("voice.ogg")).is_err(), "temp/ gets no URL");
        at_rest::write_all(&root.join("files").join(".clip.mp4"), b"dot file").expect("dot file");
        assert!(media_url(&root.join("files").join(".clip.mp4")).is_ok(), "a dot-named file gets a URL");
        at_rest::write_all(&root.join("shares").join("clip.mp4"), b"old share").expect("old share");
        assert!(media_url(&root.join("shares").join("clip.mp4")).is_err(), "shares/ gets no URL (HOL-SEC-270)");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("profiles.json"), root.join("audio_cache").join("l.wav"))
                .expect("symlink out");
            assert!(media_url(&root.join("audio_cache").join("l.wav")).is_err(), "a link out gets no URL");
        }
        #[cfg(windows)]
        {
            junction(&root.join("audio_cache").join("t"), &root.join("temp"));
            assert!(media_url(&root.join("audio_cache").join("t").join("voice.ogg")).is_err(), "a junction out gets no URL");
        }
    }

    /// A directory junction at `link` onto `target`: unlike a symlink it needs no
    /// privilege, so it is what an unprivileged process could plant.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let out = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink");
        assert!(out.status.success(), "mklink /J failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Probes beyond the list above (review of HOL-SEC-254): each stays refused,
    /// while an older dot-named send copy and a linked data root still play.
    #[test]
    fn rev254_more_escape_probes_and_honest_paths() {
        let _g = crate::node::resolver::test_lock();
        let real = crate::test_tmp::tempdir().expect("tempdir");
        let linkdir = crate::test_tmp::tempdir().expect("tempdir2");
        #[cfg(unix)]
        let rootp = {
            let l = linkdir.path().join("root_link");
            std::os::unix::fs::symlink(real.path(), &l).expect("root link");
            l
        };
        #[cfg(windows)]
        let rootp = {
            let l = linkdir.path().join("root_link");
            junction(&l, real.path());
            l
        };
        #[cfg(not(any(unix, windows)))]
        let rootp = {
            let _ = &linkdir;
            real.path().to_path_buf()
        };
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &rootp) };
        at_rest::reset_for_test();
        let db = rootp.join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"6c".repeat(32)).expect("ring");
        let root = rootp.as_path();
        at_rest::write_all(&root.join("files").join("clip.mp4"), b"content").expect("content");
        at_rest::write_all(&root.join("files").join(".v.mp4"), b"copy").expect("copy");
        std::fs::write(root.join("profiles.json"), b"{\"secret\":1}").expect("profiles");
        std::fs::create_dir_all(root.join("files_x")).unwrap();
        std::fs::write(root.join("files_x").join("a.mp4"), b"x").unwrap();
        std::fs::create_dir_all(root.join(".replaced")).unwrap();
        std::fs::write(root.join(".replaced").join("messages.db"), b"db").unwrap();

        let url = media_url(&root.join("files").join(".v.mp4")).expect("a dot-named file gets a url");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let token = path.split('/').next().expect("token").to_string();
        let s = status_of(port, &format!("/{path}"));
        assert!(s.starts_with("HTTP/1.1 200"), "a dot-named file plays through its own url: {s}");
        let s = status_of(port, &format!("/{token}/files/clip.mp4"));
        assert!(s.starts_with("HTTP/1.1 200"), "content plays under a linked root: {s}");

        for rel in [
            "files_x/a.mp4",
            "files%2F..%2F.replaced%2Fmessages.db",
            ".replaced/messages.db",
            "./files/clip.mp4",
            "/profiles.json",
            "%2F%2Fserver%2Fshare%2Fx.mp4",
            "files/clip.mp4%00",
            "files/..%5Cprofiles.json",
            "files%5C..%5C..%5Cprofiles.json",
            "files/%252e%252e/profiles.json",
            "files%00/../profiles.json",
        ] {
            let s = status_of(port, &format!("/{token}/{rel}"));
            assert!(s.starts_with("HTTP/1.1 404"), "{rel} must not be served: {s}");
        }
        let s = status_of(port, &format!("http://127.0.0.1:{port}/{token}/profiles.json"));
        assert!(s.starts_with("HTTP/1.1 404"), "absolute-form target: {s}");

        // A linked dot-named folder at the root is outside every content folder.
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join(".replaced"), root.join("files").join("r")).expect("dir link");
        #[cfg(windows)]
        junction(&root.join("files").join("r"), &root.join(".replaced"));
        #[cfg(any(unix, windows))]
        {
            let s = status_of(port, &format!("/{token}/files/r/messages.db"));
            assert!(s.starts_with("HTTP/1.1 404"), "linked dot folder at root: {s}");
        }
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }

    /// The merged path route (HOL-SEC-254 folder rule, then S6's in-flight shapes): in every
    /// content folder a dot-named file plays and each temp shape and partial is refused, also
    /// one folder down and through a link with an ordinary name; outside the content folders
    /// a dot-named file is refused by the folder rule.
    #[test]
    fn merged_route_plays_dot_content_and_refuses_every_in_flight_shape() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"7e".repeat(32)).expect("ring");
        let root = dir.path();
        let in_flight = [".blob_part_aa_bb.mp4", ".stream_send_ab.tmp", ".stream_shard_ab.tmp", ".ws_recv_ab.0.tmp", ".send_ab_0.tmp"];
        for folder in CONTENT_FOLDERS {
            at_rest::write_all(&root.join(folder).join(".holiday.mp4"), b"dot content").expect("dot");
            for name in in_flight {
                at_rest::write_all(&root.join(folder).join(name), b"in flight").expect("temp");
                at_rest::write_all(&root.join(folder).join("sub").join(name), b"in flight").expect("temp below");
            }
        }
        std::fs::create_dir_all(root.join("logs")).expect("logs");
        std::fs::write(root.join("logs").join(".holiday.mp4"), b"not content").expect("outside");

        let url = media_url(&root.join("files").join(".holiday.mp4")).expect("url");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback only");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let token = path.split('/').next().expect("token").to_string();

        for folder in CONTENT_FOLDERS {
            let s = status_of(port, &format!("/{token}/{folder}/.holiday.mp4"));
            assert!(s.starts_with("HTTP/1.1 200"), "{folder}/.holiday.mp4 is content and plays: {s}");
            for name in in_flight {
                for rel in [format!("{folder}/{name}"), format!("{folder}/sub/{name}")] {
                    let s = status_of(port, &format!("/{token}/{rel}"));
                    assert!(s.starts_with("HTTP/1.1 404"), "{rel} is in flight and must not be served: {s}");
                }
            }
        }
        let s = status_of(port, &format!("/{token}/logs/.holiday.mp4"));
        assert!(s.starts_with("HTTP/1.1 404"), "outside the content folders nothing plays: {s}");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("files").join(".blob_part_aa_bb.mp4"), root.join("files").join("plain.mp4"))
                .expect("link");
            let s = status_of(port, &format!("/{token}/files/plain.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a link to a partial is the partial: {s}");
        }
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }

    // x1-r6: of the kept picks only the ringtone plays
    /// Review rr4 F4/F5: the kept ringtone plays from `kept/ringtone/`; a kept
    /// archive (whole conversations), the kept folder itself and a link out of the
    /// ringtone folder are never served, and get no URL.
    #[test]
    fn x1_r6_only_the_kept_ringtone_is_served() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"5e".repeat(32)).expect("ring");
        let root = dir.path();
        let tone = root.join("kept").join("ringtone").join("1_0").join("bell.mp3");
        let archive = root.join("kept").join("2_0").join("chat.hollow-archive");
        let migrated = root.join("kept").join("from_ab").join("old.hollow-archive");
        at_rest::write_all(&tone, b"ring ring").expect("tone");
        at_rest::write_all(&archive, b"whole conversations").expect("archive");
        at_rest::write_all(&migrated, b"older conversations").expect("migrated");

        let url = media_url(&tone).expect("the kept ringtone gets a URL");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback only");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let token = path.split('/').next().expect("token").to_string();
        let (head, body) = http(port, &format!("GET /{token}/kept/ringtone/1_0/bell.mp3 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 200"), "the kept ringtone must play: {head}");
        assert_eq!(body, b"ring ring");

        assert!(media_url(&archive).is_err(), "a kept archive got a player URL");
        assert!(media_url(&migrated).is_err(), "a migrated archive got a player URL");
        for rel in [
            "kept/2_0/chat.hollow-archive",
            "kept/from_ab/old.hollow-archive",
            "kept/ringtone/../2_0/chat.hollow-archive",
            "kept/ringtone%2F..%2F2_0%2Fchat.hollow-archive",
            "kept/ringtone",
            "kept/ringtone/1_0",
            "kept/ringtonex/1_0/bell.mp3",
            "kept",
        ] {
            let s = status_of(port, &format!("/{token}/{rel}"));
            assert!(s.starts_with("HTTP/1.1 404"), "{rel} must not be served: {s}");
        }
        #[cfg(unix)]
        {
            let link = root.join("kept").join("ringtone").join("1_0").join("link.mp3");
            std::os::unix::fs::symlink(&archive, &link).expect("link out");
            let s = status_of(port, &format!("/{token}/kept/ringtone/1_0/link.mp3"));
            assert!(s.starts_with("HTTP/1.1 404"), "a link out of the ringtone folder must not be served: {s}");
            assert!(media_url(&link).is_err(), "a link out of the ringtone folder got a URL");
            std::os::unix::fs::symlink(root.join("kept").join("2_0"), root.join("kept").join("ringtone").join("dir"))
                .expect("dir link out");
            let s = status_of(port, &format!("/{token}/kept/ringtone/dir/chat.hollow-archive"));
            assert!(s.starts_with("HTTP/1.1 404"), "a linked folder out of the ringtone folder: {s}");
        }
        #[cfg(windows)]
        {
            junction(&root.join("kept").join("ringtone").join("dir"), &root.join("kept").join("2_0"));
            let s = status_of(port, &format!("/{token}/kept/ringtone/dir/chat.hollow-archive"));
            assert!(s.starts_with("HTTP/1.1 404"), "a junction out of the ringtone folder: {s}");
        }
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }

    // y1-archvideo: an open archive view plays
    /// An imported archive's videos and voice notes play from the folder a viewer load
    /// sealed them into, `temp/archive_view_<32 hex>/`, while that load still holds it.
    /// Nothing else in temp/ plays, nor a view folder no load holds (closed, or left by a
    /// killed process), a look-alike name, a nested file, or a link out of the view.
    #[test]
    fn y1_only_an_open_archive_view_plays_from_temp() {
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        at_rest::reset_for_test();
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        at_rest::init(&db, &"7b".repeat(32)).expect("ring");
        let root = dir.path();
        let temp = root.join("temp");

        let open = format!("archive_view_{}", "0123456789abcdef".repeat(2));
        let other = format!("archive_view_{}", "00112233445566778899aabbccddeeff");
        let shut = format!("archive_view_{}", "fedcba9876543210".repeat(2));
        // Not a case twin of another name here: a case-blind disk (macOS) would open the same folder.
        let upper = format!("archive_view_{}", "ABCDEF0123456789".repeat(2));
        let short = "archive_view_0123456789abcdef".to_string();
        let staged = "vthumb_ab12".to_string();
        let held = [&open, &other, &upper, &short, &staged];
        // A view folder is made by its load and written only while held; `shut` is one a
        // killed process left behind.
        for name in held.iter().copied().chain([&shut]) {
            std::fs::create_dir_all(temp.join(name)).expect("view folder");
            at_rest::hold_in_temp(name);
            at_rest::write_all(&temp.join(name).join("clip.mp4"), b"archived video").expect("view file");
        }
        at_rest::release_in_temp(&shut);
        at_rest::write_all(&temp.join(&open).join("sub").join("deep.mp4"), b"nested").expect("nested");
        at_rest::write_all(&temp.join("clip.mp4"), b"loose in temp").expect("loose");
        at_rest::write_all(&root.join("logs").join(&open).join("clip.mp4"), b"elsewhere").expect("elsewhere");
        at_rest::write_all(&root.join("files").join("clip.mp4"), b"content").expect("content");
        std::fs::write(root.join("profiles.json"), b"{\"secret\":1}").expect("profiles");

        let clip = temp.join(&open).join("clip.mp4");
        let url = media_url(&clip).expect("an open view's video gets a URL");
        let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback only");
        let (port_s, path) = rest.split_once('/').expect("path");
        let port: u16 = port_s.parse().expect("port");
        let token = path.split('/').next().expect("token").to_string();
        let (head, body) = http(port, &format!("GET /{path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 200"), "an open view's video must play: {head}");
        assert_eq!(body, b"archived video");
        assert!(media_url(&temp.join(&other).join("clip.mp4")).is_ok(), "a second open view plays too");

        let refused = [
            temp.join(&shut).join("clip.mp4"),
            temp.join(&upper).join("clip.mp4"),
            temp.join(&short).join("clip.mp4"),
            temp.join(&staged).join("clip.mp4"),
            temp.join(&open).join("sub").join("deep.mp4"),
            temp.join("clip.mp4"),
            temp.join(&open),
            root.join("logs").join(&open).join("clip.mp4"),
        ];
        for p in &refused {
            assert!(media_url(p).is_err(), "{p:?} got a player URL");
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let s = status_of(port, &format!("/{token}/{rel}"));
            assert!(s.starts_with("HTTP/1.1 404"), "{rel} must not be served: {s}");
        }
        for rel in [
            format!("temp/{open}/../{shut}/clip.mp4"),
            format!("temp%2F{open}%2F..%2F{shut}%2Fclip.mp4"),
            format!("temp/{open}/..%2F..%2Fprofiles.json"),
            format!("temp/{open}"),
            "temp".to_string(),
            format!("TEMP/{open}/clip.mp4"),
            format!("files/../temp/{open}/clip.mp4"),
        ] {
            let s = status_of(port, &format!("/{token}/{rel}"));
            assert!(s.starts_with("HTTP/1.1 404"), "{rel} must not be served: {s}");
        }

        #[cfg(unix)]
        {
            let out = temp.join(&open).join("link.mp4");
            std::os::unix::fs::symlink(root.join("profiles.json"), &out).expect("link out");
            assert!(media_url(&out).is_err(), "a link out of the view got a URL");
            let s = status_of(port, &format!("/{token}/temp/{open}/link.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a link out of the view must not be served: {s}");
            let across = temp.join(&open).join("hop.mp4");
            std::os::unix::fs::symlink(temp.join(&other).join("clip.mp4"), &across).expect("link across");
            let s = status_of(port, &format!("/{token}/temp/{open}/hop.mp4"));
            assert!(s.starts_with("HTTP/1.1 404"), "a link into another view must not be served: {s}");
            let linked = format!("archive_view_{}", "abababababababababababababababab");
            std::os::unix::fs::symlink(root.join("files"), temp.join(&linked)).expect("linked view");
            at_rest::hold_in_temp(&linked);
            let s = status_of(port, &format!("/{token}/temp/{linked}/clip.mp4"));
            at_rest::release_in_temp(&linked);
            assert!(s.starts_with("HTTP/1.1 404"), "a view folder linked elsewhere must not be served: {s}");
        }

        // Closing the view (close_view releases its hold) ends its URLs at once.
        at_rest::release_in_temp(&open);
        let s = status_of(port, &format!("/{path}"));
        assert!(s.starts_with("HTTP/1.1 404"), "a closed view must serve nothing: {s}");
        assert!(media_url(&clip).is_err(), "a closed view got a player URL");

        for name in held {
            at_rest::release_in_temp(name);
        }
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }
}
