//! S6 loopback tests: the `~fill/` route serves only present chunks of a fill stream, waits a
//! bounded time, honours revocation and outlives completion.

use super::*;
use crate::node::{at_rest, at_rest_server};
use std::io::{BufRead, BufReader, Read, Write};

const MIB: usize = 1 << 20;

struct Env {
    _g: std::sync::MutexGuard<'static, ()>,
    dir: crate::test_tmp::TestDir,
}

fn env() -> Env {
    let g = crate::node::resolver::test_lock();
    let dir = crate::test_tmp::tempdir().expect("tempdir");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
    at_rest::reset_for_test();
    let db = dir.path().join("messages.db").to_string_lossy().to_string();
    at_rest::init(&db, &"6d".repeat(32)).expect("ring");
    revoke_all();
    Env { _g: g, dir }
}

fn data(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect()
}

/// A partial of `bytes` in files/ holding only chunks `have`.
fn partial(env: &Env, name: &str, bytes: &[u8], have: &[u32]) -> PathBuf {
    let path = env.dir.path().join("files").join(name);
    let mut w = at_rest::Writer::create(&path, CHUNK as u32, bytes.len() as u64).expect("create");
    for &i in have {
        write_chunk(&mut w, bytes, i);
    }
    path
}

fn write_chunk(w: &mut at_rest::Writer, bytes: &[u8], i: u32) {
    let a = i as usize * MIB;
    let b = (a + MIB).min(bytes.len());
    w.write_chunk(i, &bytes[a..b]).expect("chunk");
}

fn present_of(n: u32, have: &[u32]) -> Vec<bool> {
    (0..n).map(|i| have.contains(&i)).collect()
}

struct Url {
    port: u16,
    path: String,
}

fn split(url: &str) -> Url {
    let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback");
    let (port, path) = rest.split_once('/').expect("path");
    Url { port: port.parse().expect("port"), path: format!("/{path}") }
}

/// One request; the head (empty when the server cut before answering) and the body bytes that
/// arrived before the connection ended.
fn get(port: u16, path: &str, range: Option<&str>) -> (String, Vec<u8>) {
    let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
    sock.set_read_timeout(Some(std::time::Duration::from_secs(20))).expect("timeout");
    let range = range.map(|r| format!("Range: {r}\r\n")).unwrap_or_default();
    sock.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n{range}Connection: close\r\n\r\n").as_bytes()).expect("send");
    let mut reader = BufReader::new(sock);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" => break,
            Ok(_) => head.push_str(&line),
        }
    }
    let mut body = Vec::new();
    let _ = reader.read_to_end(&mut body);
    (head, body)
}

#[test]
fn s6_the_loopback_serves_only_present_chunks_and_waits_for_a_missing_one() {
    let env = env();
    let bytes = data(2 * MIB + MIB / 2);
    let path = partial(&env, ".blob_part_a_b.mp4", &bytes, &[0, 1]);
    let e = open("dev1", "fid1", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(3, &[0, 1]));
    let u = split(&e.url().expect("url"));

    let (head, body) = get(u.port, &u.path, Some("bytes=100-199"));
    assert!(head.starts_with("HTTP/1.1 206"), "{head}");
    assert!(head.contains("Content-Type: video/mp4"), "{head}");
    assert_eq!(body, bytes[100..200]);

    // A range in the missing chunk waits; the chunk lands, the answer follows.
    let (port, p) = (u.port, u.path.clone());
    let at = 2 * MIB + 10;
    let t = std::thread::spawn(move || get(port, &p, Some(&format!("bytes={at}-{}", at + 99))));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(e.wants().contains(&2), "the waiting request asked the fill for chunk 2");
    let mut w = at_rest::Writer::open_existing(&path, bytes.len() as u64).expect("reopen");
    write_chunk(&mut w, &bytes, 2);
    e.set_present(2);
    let (head, body) = t.join().expect("join");
    assert!(head.starts_with("HTTP/1.1 206"), "{head}");
    assert_eq!(body, bytes[at..at + 100]);
}

#[test]
fn s6_a_missing_chunk_past_the_wait_ends_the_body_and_a_missing_head_is_cut() {
    let env = env();
    let bytes = data(3 * MIB);
    let path = partial(&env, ".blob_part_c_d.mp4", &bytes, &[0]);
    let e = open("dev1", "fid2", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(3, &[0]));
    let u = split(&e.url().expect("url"));

    // Head chunk missing past the wait: no answer at all, the player reconnects.
    let (head, body) = get(u.port, &u.path, Some(&format!("bytes={}-", 2 * MIB)));
    assert!(head.is_empty() && body.is_empty(), "a head that never arrived is cut: {head}");

    // Chunk 0 present, chunk 1 missing: the head is sent, the body stops at the hole.
    let (head, body) = get(u.port, &u.path, None);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains(&format!("Content-Length: {}", bytes.len())), "{head}");
    assert_eq!(body.len(), MIB, "only the present chunk is served before the cut");
    assert_eq!(body, bytes[..MIB]);
}

#[test]
fn s6_a_revoked_stream_serves_nothing_more() {
    let env = env();
    let bytes = data(MIB + 5);
    let path = partial(&env, ".blob_part_e_f.mp4", &bytes, &[0, 1]);
    let e = open("dev1", "fid3", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(2, &[0, 1]));
    let u = split(&e.url().expect("url"));
    assert!(get(u.port, &u.path, None).0.starts_with("HTTP/1.1 200"));
    revoke_file("fid3");
    let (head, body) = get(u.port, &u.path, None);
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    assert!(body.is_empty());
    assert!(find("dev1", "fid3").is_none(), "a revoked entry is never found again");
    // A new entry for the file gets a new id: the old URL stays dead.
    let again = open("dev1", "fid3", "mp4", bytes.len() as u64, &path).expect("new entry");
    assert_ne!(again.id, e.id);
    assert!(get(u.port, &u.path, None).0.starts_with("HTTP/1.1 404"));
}

#[test]
fn s6_fill_urls_need_the_token_and_a_live_stream_id() {
    let env = env();
    let bytes = data(MIB);
    let path = partial(&env, ".blob_part_g_h.mp4", &bytes, &[0]);
    let e = open("dev1", "fid4", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(1, &[0]));
    let u = split(&e.url().expect("url"));
    assert!(get(u.port, &u.path, None).0.starts_with("HTTP/1.1 200"));

    let token = u.path.trim_start_matches('/').split('/').next().expect("token").to_string();
    let wrong_token = u.path.replacen(&token, &"0".repeat(token.len()), 1);
    let unknown = format!("/{token}/~fill/{}.mp4", "a".repeat(32));
    let by_fid = format!("/{token}/~fill/fid4.mp4");
    let upper = format!("/{token}/~fill/{}.mp4", e.id.to_uppercase());
    let by_path = format!("/{token}/~fill/../files/.blob_part_g_h.mp4");
    for p in [wrong_token, unknown, by_fid, upper, by_path] {
        let (head, _) = get(u.port, &p, None);
        assert!(head.starts_with("HTTP/1.1 404"), "{p}: {head}");
    }
}

#[test]
fn s6_streams_are_bounded() {
    let env = env();
    let path = env.dir.path().join("files").join("x.mp4");
    let mut made = Vec::new();
    for i in 0..STREAMS_MAX {
        made.push(open("dev1", &format!("f{i}"), "mp4", 10, &path).expect("entry"));
    }
    age_for_test(&made[3], Duration::from_secs(30));
    let extra = open("dev1", "f-extra", "mp4", 10, &path).expect("room is made");
    assert!(find("dev1", "f3").is_none(), "the idlest unattached entry made room");
    assert_eq!(made[3].state(), State::Revoked);
    assert!(find("dev1", "f0").is_some());

    // Every live entry held by a fill: nothing is evicted, the new one waits.
    for e in made.iter().chain(std::iter::once(&extra)) {
        e.attach(&path, &[false]);
    }
    assert!(open("dev1", "f-over", "mp4", 10, &path).is_none(), "a full book of running fills takes no more");
    revoke_all();
}

#[test]
fn s6_a_paused_player_resumes_after_completion() {
    let env = env();
    let bytes = data(MIB + MIB / 3);
    let path = partial(&env, ".blob_part_i_j.mp4", &bytes, &[0, 1]);
    let e = open("dev1", "fid5", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(2, &[0, 1]));
    let u = split(&e.url().expect("url"));
    let final_path = env.dir.path().join("files").join("fid5.mp4");
    at_rest::rename(&path, &final_path).expect("rename");
    e.complete(&final_path);
    // Three idle minutes later (a paused player) the same URL still plays the final file.
    age_for_test(&e, Duration::from_secs(180));
    let _ = open("dev1", "other", "mp4", 1, &final_path); // runs the idle sweep
    let (head, body) = get(u.port, &u.path, Some("bytes=10-19"));
    assert!(head.starts_with("HTTP/1.1 206"), "{head}");
    assert_eq!(body, bytes[10..20]);
}

#[test]
fn s6_a_read_racing_the_rename_reads_the_final_file() {
    let env = env();
    let bytes = data(MIB);
    let final_path = env.dir.path().join("files").join("fid6.mp4");
    at_rest::write_all(&final_path, &bytes).expect("final");
    let gone = env.dir.path().join("files").join(".blob_part_gone.mp4");
    let e = open("dev1", "fid6", "mp4", bytes.len() as u64, &gone).expect("entry");
    e.attach(&gone, &present_of(1, &[0]));
    let u = split(&e.url().expect("url"));
    let (port, p) = (u.port, u.path.clone());
    let t = std::thread::spawn(move || get(port, &p, Some("bytes=0-99")));
    std::thread::sleep(std::time::Duration::from_millis(300));
    e.complete(&final_path);
    let (head, body) = t.join().expect("join");
    assert!(head.starts_with("HTTP/1.1 206"), "{head}");
    assert_eq!(body, bytes[..100]);
}

#[test]
fn at_rest_server_never_serves_a_partial_by_path() {
    let env = env();
    let bytes = data(1000);
    let files = env.dir.path().join("files");
    let cache = env.dir.path().join("vault_cache");
    let shares = env.dir.path().join("shares");
    let refused = [
        files.join(".blob_part_k_l.mp4"),
        files.join(".stream_send_x.tmp"),
        files.join(".stream_send_ab_12D3KooWpeer.tmp"),
        files.join(".stream_shard_ab.tmp"),
        files.join(".ws_recv_ab12.0.tmp"),
        cache.join(".send_ab12_0.tmp"),
    ];
    // Dot-named content is a user's own file name: it plays.
    let served = [files.join("clip.mp4"), files.join(".holiday.mp4"), cache.join(".send_notes.mp4"), files.join(".ws_recv_.mp4")];
    for p in refused.iter().chain(served.iter()) {
        at_rest::write_all(p, &bytes).expect("write");
    }
    for p in &served {
        let u = split(&at_rest_server::media_url(p).expect("url"));
        let (head, body) = get(u.port, &u.path, None);
        assert!(head.starts_with("HTTP/1.1 200"), "{}: {head}", p.display());
        assert_eq!(body, bytes, "{}", p.display());
    }
    for p in &refused {
        let u = split(&at_rest_server::media_url(p).expect("url"));
        let (head, _) = get(u.port, &u.path, None);
        assert!(head.starts_with("HTTP/1.1 404"), "{}: {head}", p.display());
    }
    // Hollow Share is gone (HOL-SEC-270): shares/ is no content folder, whatever the name.
    for name in ["clip.mp4", ".send_notes.mp4"] {
        let p = shares.join(name);
        at_rest::write_all(&p, &bytes).expect("write");
        assert!(at_rest_server::media_url(&p).is_err(), "{}: shares/ got a URL", p.display());
    }
}

#[test]
fn s6_wait_ready_needs_the_first_and_last_chunks() {
    let env = env();
    let bytes = data(3 * MIB);
    let path = partial(&env, ".blob_part_m_n.mp4", &bytes, &[0]);
    let e = open("dev1", "fid7", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(3, &[0]));
    let rt = crate::api::network::get_runtime();
    assert_eq!(rt.block_on(e.wait_ready(Duration::from_millis(200))), Wait::Timeout);
    assert!(e.wants().contains(&2), "the tail chunk is asked for");
    e.set_present(2);
    assert_eq!(rt.block_on(e.wait_ready(Duration::from_millis(200))), Wait::Ready);
    revoke_file("fid7");
    assert_eq!(rt.block_on(e.wait_ready(Duration::from_millis(200))), Wait::Gone);
}

/// Bytes on disk are not enough: the loopback serves a chunk only once the fill marked it
/// present (a window in flight may have written it without vouching for it yet).
#[test]
fn s6_the_loopback_serves_no_chunk_the_fill_has_not_marked() {
    let env = env();
    let bytes = data(2 * MIB);
    let path = partial(&env, ".blob_part_g_h.mp4", &bytes, &[0, 1]);
    let e = open("dev1", "fid4", "mp4", bytes.len() as u64, &path).expect("entry");
    e.attach(&path, &present_of(2, &[0]));
    let u = split(&e.url().expect("url"));
    let (head, body) = get(u.port, &u.path, None);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, bytes[..MIB], "chunk 1 is on disk but not marked: the body stops before it");
}
