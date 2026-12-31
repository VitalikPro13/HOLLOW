//! At-rest encryption for content files under the data root (issue 78).
//!
//! Format `HFE1`: a 32-byte header followed by AES-256-GCM chunks. The per-file
//! key lives in the `file_keys` table of messages.db, so it inherits whatever
//! identity protection the user chose and deleting the row is a cryptographic
//! erase. Threat model: the disk after the app is closed, uninstalled, stolen or
//! browsed. Never a live unlocked session.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use zeroize::Zeroizing;

use crate::storage::{durable, MessageStore};

const MAGIC: [u8; 4] = *b"HFE1";
const VERSION: u8 = 1;
pub const HEADER_LEN: u64 = 32;
const TAG_LEN: u64 = 16;

/// Whole-file writes use 1 MiB; chunked writers pass their transport's chunk size
/// so an out-of-order chunk maps 1:1 onto one ciphertext chunk.
pub const DEFAULT_CHUNK_SIZE: u32 = 1024 * 1024;

#[cfg_attr(not(test), allow(dead_code))]
const MIN_CHUNK_SIZE: u32 = 4096;

// ── key ring ────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct FileKey {
    key: Zeroizing<[u8; 32]>,
    nonce: [u8; 8],
}

#[derive(Clone)]
struct StoreRef {
    db_path: String,
    passphrase: String,
}

#[derive(Default)]
struct Ring {
    keys: HashMap<[u8; 16], FileKey>,
    /// Newest first: index 0 takes new rows, every entry takes deletes.
    stores: Vec<StoreRef>,
}

fn ring() -> &'static RwLock<Ring> {
    static RING: OnceLock<RwLock<Ring>> = OnceLock::new();
    RING.get_or_init(|| RwLock::new(Ring::default()))
}

/// Load the key ring from `db_path` and make it the target for new rows.
/// Idempotent per database path.
pub fn init(db_path: &str, passphrase: &str) -> Result<(), String> {
    {
        let guard = ring().read().map_err(|e| format!("Key ring lock poisoned: {e}"))?;
        if guard.stores.iter().any(|s| s.db_path == db_path) {
            return Ok(());
        }
    }
    let store = MessageStore::lease(db_path, passphrase)?;
    let rows = store.load_file_keys()?;
    drop(store);

    let mut guard = ring().write().map_err(|e| format!("Key ring lock poisoned: {e}"))?;
    for (uid, key, nonce) in rows {
        guard.keys.insert(uid, FileKey { key: Zeroizing::new(key), nonce });
    }
    guard.stores.retain(|s| s.db_path != db_path);
    guard.stores.insert(0, StoreRef {
        db_path: db_path.to_string(),
        passphrase: passphrase.to_string(),
    });
    Ok(())
}

/// Register the ring lazily for FFI entry points that can run before the node
/// starts. A locked or absent identity fails here rather than silently writing
/// plaintext.
fn ensure_ready() -> Result<(), String> {
    {
        let guard = ring().read().map_err(|e| format!("Key ring lock poisoned: {e}"))?;
        if !guard.stores.is_empty() {
            return Ok(());
        }
    }
    let id = crate::identity::load_existing_identity()?
        .ok_or("No identity is loaded, so file keys are unavailable")?;
    let proto = id
        .keypair
        .to_protobuf_encoding()
        .map_err(|e| format!("Failed to encode keypair: {e}"))?;
    let passphrase = hex::encode(&proto[..32.min(proto.len())]);
    let db_path = crate::identity::data_dir()?
        .join("messages.db")
        .to_string_lossy()
        .to_string();
    init(&db_path, &passphrase)
}

fn ring_key(uid: &[u8; 16]) -> Option<FileKey> {
    ring().read().ok().and_then(|g| g.keys.get(uid).cloned())
}

fn lookup_key(uid: &[u8; 16]) -> Option<FileKey> {
    if let Some(fk) = ring_key(uid) {
        return Some(fk);
    }
    // An unloaded ring looks exactly like a missing key: an FFI read can run before
    // the node starts, and an import drops the ring with the database it came from.
    // A genuine miss costs one query.
    ensure_ready().ok()?;
    ring_key(uid).or_else(|| load_one_key(uid))
}

/// A row written after our ring loaded, by another process sharing the database (the
/// iOS push extension, a push fetch). The ring's write lock spans the query, so a
/// `forget_key` racing it cannot leave the key cached after its row is gone.
fn load_one_key(uid: &[u8; 16]) -> Option<FileKey> {
    let mut guard = ring().write().ok()?;
    if let Some(fk) = guard.keys.get(uid) {
        return Some(fk.clone());
    }
    let stores = guard.stores.clone();
    let (key, nonce) = stores.iter().find_map(|s| MessageStore::lease(&s.db_path, &s.passphrase).ok()?.load_file_key(uid).ok().flatten())?;
    let fk = FileKey { key: Zeroizing::new(key), nonce };
    guard.keys.insert(*uid, fk.clone());
    Some(fk)
}

fn mint_key() -> Result<([u8; 16], FileKey), String> {
    let mut uid = [0u8; 16];
    getrandom::fill(&mut uid).map_err(|e| format!("RNG failed: {e}"))?;
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut key[..]).map_err(|e| format!("RNG failed: {e}"))?;
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|e| format!("RNG failed: {e}"))?;
    Ok((uid, FileKey { key, nonce }))
}

fn write_target() -> Result<StoreRef, String> {
    ensure_ready()?;
    let guard = ring().read().map_err(|e| format!("Key ring lock poisoned: {e}"))?;
    guard.stores.first().cloned().ok_or_else(|| "File key store is not ready".to_string())
}

/// Persist the row BEFORE any ciphertext exists, so a crash can only ever leave
/// an orphan row, never an unreadable file.
fn persist_key(uid: &[u8; 16], fk: &FileKey) -> Result<(), String> {
    let target = write_target()?;
    let store = MessageStore::lease(&target.db_path, &target.passphrase)?;
    store.insert_file_key(uid, &fk.key, &fk.nonce)?;
    let mut guard = ring().write().map_err(|e| format!("Key ring lock poisoned: {e}"))?;
    guard.keys.insert(*uid, fk.clone());
    Ok(())
}

fn forget_key(uid: &[u8; 16]) {
    let stores = ring().read().ok().map(|g| g.stores.clone()).unwrap_or_default();
    for s in &stores {
        if let Ok(store) = MessageStore::lease(&s.db_path, &s.passphrase) {
            let _ = store.delete_file_key(uid);
        }
    }
    if let Ok(mut guard) = ring().write() {
        guard.keys.remove(uid);
    }
}

// ── format ──────────────────────────────────────────────────────────────────

struct Header {
    chunk_size: u32,
    uid: [u8; 16],
}

fn parse_header(buf: &[u8; 32]) -> Option<Header> {
    if buf[..4] != MAGIC || buf[4] != VERSION {
        return None;
    }
    let chunk_size = u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]);
    if chunk_size == 0 {
        return None;
    }
    let mut uid = [0u8; 16];
    uid.copy_from_slice(&buf[10..26]);
    Some(Header { chunk_size, uid })
}

fn build_header(chunk_size: u32, uid: &[u8; 16]) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[..4].copy_from_slice(&MAGIC);
    buf[4] = VERSION;
    buf[5..9].copy_from_slice(&chunk_size.to_le_bytes());
    buf[10..26].copy_from_slice(uid);
    buf
}

/// Read the header, or `None` when the file is legacy plaintext.
fn read_header(path: &Path) -> Result<Option<(Header, u64)>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Failed to stat file: {e}"))?;
    let len = meta.len();
    if len < HEADER_LEN {
        return Ok(None);
    }
    let mut f = File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
    let mut buf = [0u8; 32];
    f.read_exact(&mut buf).map_err(|e| format!("Failed to read header: {e}"))?;
    Ok(parse_header(&buf).map(|h| (h, len)))
}

fn chunk_count_from_len(file_len: u64, chunk_size: u32) -> u32 {
    let body = file_len.saturating_sub(HEADER_LEN);
    body.div_ceil(chunk_size as u64 + TAG_LEN) as u32
}

fn plain_len_from(file_len: u64, chunk_size: u32) -> u64 {
    let body = file_len.saturating_sub(HEADER_LEN);
    let n = chunk_count_from_len(file_len, chunk_size) as u64;
    body.saturating_sub(n * TAG_LEN)
}

fn cipher_len_for(total_len: u64, chunk_size: u32) -> u64 {
    let n = total_len.div_ceil(chunk_size as u64);
    HEADER_LEN + total_len + n * TAG_LEN
}

fn chunk_nonce(file_nonce: &[u8; 8], index: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(file_nonce);
    n[8..].copy_from_slice(&index.to_le_bytes());
    n
}

fn chunk_aad(uid: &[u8; 16], index: u32, last: bool) -> [u8; 21] {
    let mut aad = [0u8; 21];
    aad[..16].copy_from_slice(uid);
    aad[16..20].copy_from_slice(&index.to_le_bytes());
    aad[20] = u8::from(last);
    aad
}

fn seal(fk: &FileKey, uid: &[u8; 16], index: u32, last: bool, pt: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*fk.key));
    let aad = chunk_aad(uid, index, last);
    cipher
        .encrypt(&Nonce::from(chunk_nonce(&fk.nonce, index)), Payload { msg: pt, aad: &aad })
        .map_err(|e| format!("Failed to encrypt file chunk: {e}"))
}

fn open_chunk(fk: &FileKey, uid: &[u8; 16], index: u32, last: bool, ct: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*fk.key));
    let aad = chunk_aad(uid, index, last);
    cipher
        .decrypt(&Nonce::from(chunk_nonce(&fk.nonce, index)), Payload { msg: ct, aad: &aad })
        .map_err(|_| "File chunk failed authentication".to_string())
}

// ── reading ─────────────────────────────────────────────────────────────────

/// True when `path` carries the at-rest header.
pub fn is_encrypted(path: &Path) -> bool {
    matches!(read_header(path), Ok(Some(_)))
}

/// Plaintext byte length. A legacy plaintext file reports its file length.
pub fn plaintext_len(path: &Path) -> Result<u64, String> {
    match read_header(path)? {
        Some((h, len)) => Ok(plain_len_from(len, h.chunk_size)),
        None => std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| format!("Failed to stat file: {e}")),
    }
}

/// A file opened for reading, judged by the header in the handle it is read from.
enum Opened {
    Plain(File),
    Sealed { file: File, header: Header, len: u64, key: FileKey },
}

/// Open `path` with the key its header names. A writer can swap a newer file in and
/// retire the old key between our open and the lookup; the path then names the newer
/// file, which we read instead.
fn open_for_read(path: &Path) -> Result<Opened, String> {
    open_for_read_with(path, &lookup_key)
}

fn open_for_read_with(path: &Path, lookup: &dyn Fn(&[u8; 16]) -> Option<FileKey>) -> Result<Opened, String> {
    for _ in 0..3 {
        let mut file = File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
        let len = file.metadata().map_err(|e| format!("Failed to stat file: {e}"))?.len();
        let mut buf = [0u8; HEADER_LEN as usize];
        let header = if len < HEADER_LEN {
            None
        } else {
            file.read_exact(&mut buf).map_err(|e| format!("Failed to read header: {e}"))?;
            parse_header(&buf)
        };
        let Some(header) = header else {
            file.rewind().map_err(|e| format!("Failed to seek: {e}"))?;
            return Ok(Opened::Plain(file));
        };
        if let Some(key) = lookup(&header.uid) {
            return Ok(Opened::Sealed { file, header, len, key });
        }
        let swapped = read_header(path).ok().flatten().is_some_and(|(now, _)| now.uid != header.uid);
        if !swapped {
            break;
        }
    }
    Err("File key missing".to_string())
}

/// Decrypt a whole file. A file with no header is legacy plaintext and passes
/// through; a header whose key row is gone is an error, never a passthrough.
pub fn read_all(path: &Path) -> Result<Vec<u8>, String> {
    read_opened(open_for_read(path)?)
}

fn read_opened(opened: Opened) -> Result<Vec<u8>, String> {
    let (mut f, h, len, fk) = match opened {
        Opened::Plain(mut f) => {
            let mut out = Vec::new();
            f.read_to_end(&mut out).map_err(|e| format!("Failed to read file: {e}"))?;
            return Ok(out);
        }
        Opened::Sealed { file, header, len, key } => (file, header, len, key),
    };
    let n = chunk_count_from_len(len, h.chunk_size);
    f.seek(SeekFrom::Start(HEADER_LEN)).map_err(|e| format!("Failed to seek: {e}"))?;

    let mut out = Vec::with_capacity(plain_len_from(len, h.chunk_size) as usize);
    let mut buf = vec![0u8; h.chunk_size as usize + TAG_LEN as usize];
    let mut remaining = len - HEADER_LEN;
    for idx in 0..n {
        let take = remaining.min(h.chunk_size as u64 + TAG_LEN) as usize;
        f.read_exact(&mut buf[..take]).map_err(|e| format!("Failed to read chunk: {e}"))?;
        out.extend_from_slice(&open_chunk(&fk, &h.uid, idx, idx + 1 == n, &buf[..take])?);
        remaining -= take as u64;
    }
    Ok(out)
}

/// Decrypt only the chunks `offset..offset+len` touches.
pub fn read_range(path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, String> {
    let (mut f, h, file_len, fk) = match open_for_read(path)? {
        Opened::Plain(mut f) => {
            f.seek(SeekFrom::Start(offset)).map_err(|e| format!("Failed to seek: {e}"))?;
            let mut out = vec![0u8; len];
            let mut filled = 0usize;
            while filled < len {
                match f.read(&mut out[filled..]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) => return Err(format!("Failed to read file: {e}")),
                }
            }
            out.truncate(filled);
            return Ok(out);
        }
        Opened::Sealed { file, header, len, key } => (file, header, len, key),
    };
    let total = plain_len_from(file_len, h.chunk_size);
    if offset >= total || len == 0 {
        return Ok(Vec::new());
    }
    let end = (offset + len as u64).min(total);
    let n = chunk_count_from_len(file_len, h.chunk_size);
    let cs = h.chunk_size as u64;
    let first = (offset / cs) as u32;
    let last = ((end - 1) / cs) as u32;

    let mut out = Vec::with_capacity((end - offset) as usize);
    for idx in first..=last {
        let at = HEADER_LEN + idx as u64 * (cs + TAG_LEN);
        let take = (file_len - at).min(cs + TAG_LEN) as usize;
        f.seek(SeekFrom::Start(at)).map_err(|e| format!("Failed to seek: {e}"))?;
        let mut buf = vec![0u8; take];
        f.read_exact(&mut buf).map_err(|e| format!("Failed to read chunk: {e}"))?;
        let pt = open_chunk(&fk, &h.uid, idx, idx + 1 == n, &buf)?;
        let base = idx as u64 * cs;
        let lo = offset.saturating_sub(base).min(pt.len() as u64) as usize;
        let hi = (end - base).min(pt.len() as u64) as usize;
        out.extend_from_slice(&pt[lo..hi]);
    }
    Ok(out)
}

/// A content file opened once and read anywhere through that one handle, at most
/// [`CHUNKS_HELD`] chunks in memory: a pass that plans from a file and then streams
/// it reads the same file both times, whatever replaces the path meanwhile.
pub struct Reader {
    file: File,
    /// None for a legacy plaintext file.
    sealed: Option<SealedFile>,
    len: u64,
    pos: u64,
}

struct SealedFile {
    header: Header,
    file_len: u64,
    key: FileKey,
    chunks: u32,
    /// Decrypted chunks, the most recently used last.
    held: Vec<(u32, Vec<u8>)>,
    sealed_buf: Vec<u8>,
}

#[cfg(test)]
thread_local! {
    /// Chunks this thread's readers decrypted.
    pub(crate) static READER_CHUNKS_OPENED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Chunks a [`Reader`] keeps decrypted: a walk that takes turns between a
/// track's three sample tables decrypts each chunk about once.
const CHUNKS_HELD: usize = 3;

impl Reader {
    pub fn open(path: &Path) -> Result<Reader, String> {
        Ok(match open_for_read(path)? {
            Opened::Plain(file) => {
                let len = file.metadata().map_err(|e| format!("Failed to stat file: {e}"))?.len();
                Reader { file, sealed: None, len, pos: 0 }
            }
            Opened::Sealed { file, header, len, key } => {
                let plain = plain_len_from(len, header.chunk_size);
                let chunks = chunk_count_from_len(len, header.chunk_size);
                let sealed = SealedFile { header, file_len: len, key, chunks, held: Vec::new(), sealed_buf: Vec::new() };
                Reader { file, sealed: Some(sealed), len: plain, pos: 0 }
            }
        })
    }

    /// Plaintext length when opened.
    pub fn plain_len(&self) -> u64 {
        self.len
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(s) = self.sealed.as_mut() else {
            let n = self.file.read(buf)?;
            self.pos += n as u64;
            return Ok(n);
        };
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let cs = s.header.chunk_size as u64;
        let idx = (self.pos / cs) as u32;
        if let Some(p) = s.held.iter().position(|h| h.0 == idx) {
            let hit = s.held.remove(p);
            s.held.push(hit);
        } else {
            if s.held.len() >= CHUNKS_HELD {
                s.held.remove(0);
            }
            let at = HEADER_LEN + idx as u64 * (cs + TAG_LEN);
            let take = (s.file_len - at).min(cs + TAG_LEN) as usize;
            self.file.seek(SeekFrom::Start(at))?;
            s.sealed_buf.resize(take, 0);
            self.file.read_exact(&mut s.sealed_buf)?;
            let pt = open_chunk(&s.key, &s.header.uid, idx, idx + 1 == s.chunks, &s.sealed_buf)
                .map_err(std::io::Error::other)?;
            #[cfg(test)]
            READER_CHUNKS_OPENED.with(|n| n.set(n.get() + 1));
            s.held.push((idx, pt));
        }
        let Some((_, pt)) = s.held.last() else { return Ok(0) };
        let off = (self.pos - idx as u64 * cs) as usize;
        let n = buf.len().min(pt.len().saturating_sub(off));
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf[..n].copy_from_slice(&pt[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        }
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start"))?;
        if self.sealed.is_none() {
            self.file.seek(SeekFrom::Start(at))?;
        }
        self.pos = at;
        Ok(at)
    }
}

/// Decrypt `src` into `dest`, streaming a chunk at a time. Returns bytes written.
pub fn export_to(src: &Path, dest: &Path) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    export_with(src, || File::create(dest).map_err(|e| format!("Failed to create file: {e}")))
}

/// [`export_to`] into the file `create` opens, once `src` opened.
fn export_with(src: &Path, create: impl FnOnce() -> Result<File, String>) -> Result<u64, String> {
    let (mut inf, h, len, fk) = match open_for_read(src)? {
        Opened::Plain(mut f) => {
            let mut out = create()?;
            return std::io::copy(&mut f, &mut out).map_err(|e| format!("Failed to copy file: {e}"));
        }
        Opened::Sealed { file, header, len, key } => (file, header, len, key),
    };
    let mut out = create()?;
    decrypt_to(&mut inf, &h, len, &fk, &mut out)
}

/// Decrypt the sealed file `inf` reads (`len` bytes, header `h`) into `out`, a chunk at
/// a time. Returns bytes written.
fn decrypt_to(inf: &mut File, h: &Header, len: u64, fk: &FileKey, out: &mut File) -> Result<u64, String> {
    let n = chunk_count_from_len(len, h.chunk_size);
    inf.seek(SeekFrom::Start(HEADER_LEN)).map_err(|e| format!("Failed to seek: {e}"))?;
    let mut buf = vec![0u8; h.chunk_size as usize + TAG_LEN as usize];
    let mut remaining = len - HEADER_LEN;
    let mut written = 0u64;
    for idx in 0..n {
        let take = remaining.min(h.chunk_size as u64 + TAG_LEN) as usize;
        inf.read_exact(&mut buf[..take]).map_err(|e| format!("Failed to read chunk: {e}"))?;
        let pt = open_chunk(fk, &h.uid, idx, idx + 1 == n, &buf[..take])?;
        out.write_all(&pt).map_err(|e| format!("Failed to write file: {e}"))?;
        written += pt.len() as u64;
        remaining -= take as u64;
    }
    out.flush().map_err(|e| format!("Failed to flush file: {e}"))?;
    Ok(written)
}

// ── writing ─────────────────────────────────────────────────────────────────

/// The temp of one write, named by its key: two writers of one path never share a
/// half-written temp.
fn tmp_sibling(path: &Path, uid: &[u8; 16]) -> PathBuf {
    first_touch();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    path.with_file_name(format!("{name}.{}.hfe.tmp", hex::encode(&uid[..8])))
}

/// `{target}.{16 lowercase hex}.hfe.tmp`, split into the target's name and the key tag.
fn temp_parts(name: &str) -> Option<(&str, &str)> {
    let (target, tag) = name.strip_suffix(".hfe.tmp")?.rsplit_once('.')?;
    let hex = tag.len() == 16 && tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (hex && !target.is_empty()).then_some((target, tag))
}

/// When this process first touched the at-rest layer: every temp it writes is newer,
/// so the boot sweep never takes a live writer's temp.
fn first_touch() -> SystemTime {
    static AT: OnceLock<SystemTime> = OnceLock::new();
    *AT.get_or_init(SystemTime::now)
}

/// Coarse filesystems stamp modification times to a second or two.
const MTIME_SLACK: Duration = Duration::from_secs(3);

fn older_than(path: &Path, cutoff: SystemTime) -> bool {
    std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t + MTIME_SLACK < cutoff)
}

/// Held while a file's bytes are swapped, truncated, moved or unlinked, so the key that
/// change retires is always the key of the file it replaced. Per process: the iOS push
/// extension writes under a lock of its own.
fn swap_lock() -> MutexGuard<'static, ()> {
    static SWAP: Mutex<()> = Mutex::new(());
    SWAP.lock().unwrap_or_else(|p| p.into_inner())
}

/// A temp a write of an earlier run left (modified before `cutoff`), removed with the
/// key row its header names when its name tags that key, the temp's own.
fn remove_orphan_temp(path: &Path, cutoff: SystemTime) {
    if !older_than(path, cutoff) {
        return;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tag = temp_parts(&name).map(|(_, tag)| tag);
    let uid = read_header(path).ok().flatten().map(|(h, _)| h.uid).filter(|u| tag.is_some_and(|t| t == hex::encode(&u[..8])));
    if std::fs::remove_file(path).is_ok()
        && let Some(uid) = uid
    {
        forget_key(&uid);
    }
}

/// Temps a write of `target` that died mid-way left beside it, in either naming.
fn remove_orphan_temps(target: &Path, cutoff: SystemTime) {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else { return };
    let name = name.to_string_lossy();
    let legacy = format!("{name}.hfe.tmp");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let n = entry.file_name().to_string_lossy().to_string();
        if n == legacy || temp_parts(&n).is_some_and(|(t, _)| t == name) {
            remove_orphan_temp(&entry.path(), cutoff);
        }
    }
}

/// Encrypt `plaintext` to `path`, replacing whatever is there. Atomic: the
/// ciphertext lands on a sibling temp and is renamed over the target.
pub fn write_all(path: &Path, plaintext: &[u8]) -> Result<(), String> {
    land_sealed(path, true, |tmp, uid, fk| write_sealed(tmp, uid, fk, DEFAULT_CHUNK_SIZE, plaintext))
}

/// [`write_all`] for bytes somebody sent us, on the event loop's time: the sync of the name
/// is not waited for. A cut that takes the name leaves a missing file, asked for again;
/// a file only we hold, one we send, goes through [`write_all`].
pub(crate) fn write_received(path: &Path, plaintext: &[u8]) -> Result<(), String> {
    land_sealed(path, false, |tmp, uid, fk| write_sealed(tmp, uid, fk, DEFAULT_CHUNK_SIZE, plaintext))
}

/// Seal a copy of the plaintext file `src` (outside the data root) to `dest`, one chunk
/// in memory at a time, as [`write_all`] lands it; returns the bytes sealed. `src` is
/// opened without following a link and must be a regular file; it is left in place.
pub fn seal_from(src: &Path, dest: &Path) -> Result<u64, String> {
    let mut file = open_no_follow(src).map_err(|e| format!("Failed to open file: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("Failed to stat file: {e}"))?;
    if !meta.is_file() {
        return Err("Not a regular file".to_string());
    }
    let len = meta.len();
    land_sealed(dest, true, |tmp, uid, fk| write_sealed_from_reader(tmp, uid, fk, DEFAULT_CHUNK_SIZE, &mut file, len))?;
    Ok(len)
}

/// `fill` seals into a temp under a new key, which then replaces whatever `path` held.
/// `wait` = the caller goes on only once the name is on disk.
fn land_sealed(
    path: &Path,
    wait: bool,
    fill: impl FnOnce(&Path, &[u8; 16], &FileKey) -> Result<(), String>,
) -> Result<(), String> {
    // What is kept outlives a power cut; an open archive view's copies go with the view.
    let mut kept = true;
    if let Some(parent) = path.parent() {
        match archive_view_of(parent) {
            // A view folder lives only while its load holds it, and only that load makes
            // it: a poster cut ending after the viewer closed must not bring it back.
            Some(view) if !is_held_in_temp(&view) => return Err("This archive view is closed".to_string()),
            Some(_) => kept = false,
            None => {
                let _ = std::fs::create_dir_all(parent);
            }
        }
    }
    let (uid, fk) = mint_key()?;
    persist_key(&uid, &fk)?;
    let tmp = tmp_sibling(path, &uid);
    if let Err(e) = fill(&tmp, &uid, &fk).and_then(|()| if kept { sync_temp(&tmp) } else { Ok(()) }) {
        let _ = std::fs::remove_file(&tmp);
        forget_key(&uid);
        return Err(e);
    }
    // The target may still be a legacy plaintext file or an older ciphertext:
    // its key row dies with it.
    let swap = swap_lock();
    let old_uid = read_header(path).ok().flatten().map(|(h, _)| h.uid);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        forget_key(&uid);
        format!("Failed to replace file: {e}")
    })?;
    drop(swap);
    // The replaced copy's key goes after the new name is on disk: a cut before that brings
    // the old copy back, and without its key it would lie there whole and unreadable.
    let forget_old = move || {
        if let Some(old) = &old_uid {
            forget_key(old);
        }
    };
    match (kept, wait) {
        (false, _) => forget_old(),
        (true, true) => {
            durable::sync_name(path, old_uid.is_some());
            forget_old();
        }
        (true, false) => durable::sync_name_soon(path, old_uid.is_some(), forget_old),
    }
    Ok(())
}

/// A temp's bytes and its key row on disk before it takes a file's name: the row that calls
/// the file complete is synced soon after, and nobody asks again for a complete file or for
/// one lying there under a lost key. Both at once, as the event loop may be waiting.
pub(crate) fn sync_temp(tmp: &Path) -> Result<(), String> {
    std::thread::scope(|scope| {
        let key = scope.spawn(sync_keys);
        let bytes = durable::sync_file(tmp).map_err(|e| write_error("Failed to save the file", e));
        bytes.and(key.join().unwrap_or_else(|_| Err("Failed to save the file key".to_string())))
    })
}

/// The key rows written so far are on disk.
fn sync_keys() -> Result<(), String> {
    let target = write_target()?;
    MessageStore::lease(&target.db_path, &target.passphrase)?.sync_log()
}

/// Seal `total_len` bytes read from `src`, one chunk in memory at a time. The
/// boot sweep seals files of any size, so none is ever held whole.
fn write_sealed_from_reader<R: Read>(
    path: &Path,
    uid: &[u8; 16],
    fk: &FileKey,
    chunk_size: u32,
    src: &mut R,
    total_len: u64,
) -> Result<(), String> {
    let mut out = File::create(path).map_err(|e| format!("Failed to create file: {e}"))?;
    out.write_all(&build_header(chunk_size, uid)).map_err(|e| format!("Failed to write file: {e}"))?;
    let cs = chunk_size as u64;
    let n = total_len.div_ceil(cs) as u32;
    let mut buf = vec![0u8; chunk_size as usize];
    for idx in 0..n {
        let want = if idx + 1 == n {
            (total_len - idx as u64 * cs) as usize
        } else {
            chunk_size as usize
        };
        src.read_exact(&mut buf[..want]).map_err(|e| format!("Failed to read file: {e}"))?;
        let ct = seal(fk, uid, idx, idx + 1 == n, &buf[..want])?;
        out.write_all(&ct).map_err(|e| format!("Failed to write file: {e}"))?;
    }
    out.flush().map_err(|e| format!("Failed to flush file: {e}"))
}

fn write_sealed(
    path: &Path,
    uid: &[u8; 16],
    fk: &FileKey,
    chunk_size: u32,
    plaintext: &[u8],
) -> Result<(), String> {
    let mut f = File::create(path).map_err(|e| format!("Failed to create file: {e}"))?;
    f.write_all(&build_header(chunk_size, uid)).map_err(|e| format!("Failed to write file: {e}"))?;
    let cs = chunk_size as usize;
    let n = plaintext.len().div_ceil(cs);
    for idx in 0..n {
        let lo = idx * cs;
        let hi = (lo + cs).min(plaintext.len());
        let ct = seal(fk, uid, idx as u32, idx + 1 == n, &plaintext[lo..hi])?;
        f.write_all(&ct).map_err(|e| format!("Failed to write file: {e}"))?;
    }
    f.flush().map_err(|e| format!("Failed to flush file: {e}"))
}

/// How a failed write reads: a full disk (ENOSPC, Windows' disk-full codes) says so in
/// words [`is_disk_full`] knows, so a caller can name it instead of the OS text.
pub(crate) fn write_error(what: &str, e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::StorageFull {
        format!("{what}: {DISK_FULL}")
    } else {
        format!("{what}: {e}")
    }
}

const DISK_FULL: &str = "the disk is full";

/// Whether a [`Writer`] error came from a full disk.
pub(crate) fn is_disk_full(error: &str) -> bool {
    error.ends_with(DISK_FULL)
}

/// Random-order chunk writer, so a transfer chunk maps 1:1 onto one ciphertext
/// chunk and never needs the neighbours it has not downloaded yet. No caller since
/// Hollow Share went; kept for the chunked fills of Storage Nodes.
#[cfg_attr(not(test), allow(dead_code))]
pub struct Writer {
    file: File,
    uid: [u8; 16],
    fk: FileKey,
    chunk_size: u32,
    total_len: u64,
    chunk_count: u32,
}

#[cfg_attr(not(test), allow(dead_code))]
impl Writer {
    /// Create `path` at its full ciphertext length with a fresh key row.
    pub fn create(path: &Path, chunk_size: u32, total_len: u64) -> Result<Writer, String> {
        // A wire-supplied chunk size can reach here, and a
        // tiny one turns a modest file into a huge sparse allocation: 16 tag bytes
        // per chunk.
        if chunk_size < MIN_CHUNK_SIZE {
            return Err("Chunk size is too small".to_string());
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (uid, fk) = mint_key()?;
        persist_key(&uid, &fk)?;
        let file = {
            // The target may hold an older ciphertext whose key row would otherwise
            // outlive the bytes it unlocks. The header lands under the lock too, so a
            // swap never reads a truncated file as one without a key.
            let _swap = swap_lock();
            let old_uid = read_header(path).ok().flatten().map(|(h, _)| h.uid);
            let opened = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path);
            let mut file = match opened {
                Ok(file) => file,
                Err(e) => {
                    forget_key(&uid);
                    return Err(format!("Failed to create file: {e}"));
                }
            };
            if let Some(old) = old_uid {
                forget_key(&old);
            }
            #[cfg(not(test))]
            let wrote = file.write_all(&build_header(chunk_size, &uid));
            #[cfg(test)]
            let wrote = match header_failure_for_test() {
                Some(kind) => Err(std::io::Error::from(kind)),
                None => file.write_all(&build_header(chunk_size, &uid)),
            };
            // A torn header names no uid, so nothing that removes the file could forget its row.
            if let Err(e) = wrote {
                forget_key(&uid);
                return Err(write_error("Failed to write header", e));
            }
            file
        };
        file.set_len(cipher_len_for(total_len, chunk_size))
            .map_err(|e| write_error("Failed to size file", e))?;
        Ok(Writer {
            file,
            uid,
            fk,
            chunk_size,
            total_len,
            chunk_count: total_len.div_ceil(chunk_size as u64) as u32,
        })
    }

    /// Reopen a partial written by an earlier run, taking its chunk size from
    /// the header (a storage-node fill resuming, S6).
    pub fn open_existing(path: &Path, total_len: u64) -> Result<Writer, String> {
        let (h, _) = read_header(path)?.ok_or("File is not at-rest encrypted")?;
        let fk = lookup_key(&h.uid).ok_or("File key missing")?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("Failed to open file: {e}"))?;
        file.set_len(cipher_len_for(total_len, h.chunk_size))
            .map_err(|e| format!("Failed to size file: {e}"))?;
        Ok(Writer {
            file,
            uid: h.uid,
            fk,
            chunk_size: h.chunk_size,
            total_len,
            chunk_count: total_len.div_ceil(h.chunk_size as u64) as u32,
        })
    }

    pub fn write_chunk(&mut self, index: u32, plaintext: &[u8]) -> Result<(), String> {
        if index >= self.chunk_count {
            return Err("Chunk index is past the end of the file".to_string());
        }
        let cs = self.chunk_size as u64;
        let expect = if index + 1 == self.chunk_count {
            (self.total_len - index as u64 * cs) as usize
        } else {
            cs as usize
        };
        if plaintext.len() != expect {
            return Err("Chunk length does not match the file layout".to_string());
        }
        let at = HEADER_LEN + index as u64 * (cs + TAG_LEN);
        // Re-sealing a slot under the same key and nonce with different plaintext is
        // GCM nonce reuse, so it is refused; an identical rewrite is a retransmit and
        // is dropped. Callers hash-check the chunk first, so this guards the
        // primitive rather than a live path.
        if let Some(existing) = self.sealed_chunk(index, at, expect)? {
            return if existing == plaintext {
                Ok(())
            } else {
                Err("Refusing to rewrite a file chunk with different bytes".to_string())
            };
        }
        let ct = seal(&self.fk, &self.uid, index, index + 1 == self.chunk_count, plaintext)?;
        self.file.seek(SeekFrom::Start(at)).map_err(|e| format!("Failed to seek: {e}"))?;
        self.file.write_all(&ct).map_err(|e| write_error("Failed to write chunk", e))?;
        self.file.flush().map_err(|e| write_error("Failed to flush file", e))
    }

    /// Which chunk slots hold a chunk that opens under this file's key. A slot torn by a
    /// crash fails to open and reads as absent, so it is written again with the same bytes.
    pub fn present_chunks(&mut self) -> Result<Vec<bool>, String> {
        let cs = self.chunk_size as u64;
        let mut out = Vec::with_capacity(self.chunk_count as usize);
        for i in 0..self.chunk_count {
            let len = if i + 1 == self.chunk_count {
                (self.total_len - i as u64 * cs) as usize
            } else {
                cs as usize
            };
            let at = HEADER_LEN + i as u64 * (cs + TAG_LEN);
            out.push(self.sealed_chunk(i, at, len)?.is_some());
        }
        Ok(out)
    }

    /// The plaintext already sealed at `index`, or `None` for an untouched slot.
    /// `set_len` zero-fills, and a real tag is never all zeros, so 16 bytes decide
    /// it without reading the chunk.
    fn sealed_chunk(
        &mut self,
        index: u32,
        at: u64,
        plain_len: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        const TAG: usize = TAG_LEN as usize;
        self.file
            .seek(SeekFrom::Start(at + plain_len as u64))
            .map_err(|e| format!("Failed to seek: {e}"))?;
        let mut tag = [0u8; TAG];
        if self.file.read_exact(&mut tag).is_err() || tag == [0u8; TAG] {
            return Ok(None);
        }
        self.file.seek(SeekFrom::Start(at)).map_err(|e| format!("Failed to seek: {e}"))?;
        let mut buf = vec![0u8; plain_len + TAG];
        if self.file.read_exact(&mut buf).is_err() {
            return Ok(None);
        }
        Ok(open_chunk(&self.fk, &self.uid, index, index + 1 == self.chunk_count, &buf).ok())
    }
}

/// Unlink `path` and destroy its key row, which is the cryptographic erase.
pub fn remove(path: &Path) -> Result<(), String> {
    let _swap = swap_lock();
    let uid = read_header(path).ok().flatten().map(|(h, _)| h.uid);
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("Failed to delete file: {e}")),
    }
    if let Some(uid) = uid {
        forget_key(&uid);
    }
    Ok(())
}

/// Whether a file that should hold `size` bytes lies at `path` in another length: a power
/// cut can leave a file's name without its bytes, or with some of them. A length no whole
/// copy has is told from the folder alone; only then is the file opened. `None` = whole, or
/// not readable now; else its length on disk, for [`remove_cut`].
pub(crate) fn cut_length(path: &Path, size: u64) -> Option<u64> {
    let len = std::fs::metadata(path).ok()?.len();
    let whole = len == size || len == cipher_len_for(size, DEFAULT_CHUNK_SIZE);
    (!whole && plaintext_len(path).ok()? != size).then_some(len)
}

/// Whether the last byte of the file at `path` reads: a sealed file cut short has no last
/// chunk that opens.
pub(crate) fn ends_whole(path: &Path) -> bool {
    plaintext_len(path).is_ok_and(|len| len > 0 && read_range(path, len - 1, 1).is_ok_and(|last| last.len() == 1))
}

/// [`remove`] what a power cut left at `path`, only while it still has the `len` bytes it
/// was judged by: a whole copy landed there since is left alone.
pub(crate) fn remove_cut(path: &Path, len: u64) -> Result<bool, String> {
    let _swap = swap_lock();
    if std::fs::metadata(path).map(|m| m.len()).ok() != Some(len) {
        return Ok(false);
    }
    let uid = read_header(path).ok().flatten().map(|(h, _)| h.uid);
    std::fs::remove_file(path).map_err(|e| format!("Failed to delete file: {e}"))?;
    if let Some(uid) = uid {
        forget_key(&uid);
    }
    Ok(true)
}

/// [`remove`], only while `path` still holds the sealed file `uid` names: a file written
/// there since the caller judged it (a re-download landing) is left alone. `Ok(false)` =
/// nothing removed.
pub(crate) fn remove_if_uid(path: &Path, uid: &[u8; 16]) -> Result<bool, String> {
    let _swap = swap_lock();
    if read_header(path).ok().flatten().map(|(h, _)| h.uid) != Some(*uid) {
        return Ok(false);
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("Failed to delete file: {e}")),
    }
    forget_key(uid);
    Ok(true)
}

/// Move a file. The uid lives in the header, so a rename costs nothing; a sealed file
/// it replaces loses its key row with its bytes.
#[cfg_attr(not(test), allow(dead_code))]
pub fn rename(from: &Path, to: &Path) -> Result<(), String> {
    sync_temp(from)?;
    let swap = swap_lock();
    let moved = read_header(from).ok().flatten().map(|(h, _)| h.uid);
    let replaced = read_header(to).ok().flatten().map(|(h, _)| h.uid).filter(|u| Some(*u) != moved);
    std::fs::rename(from, to).map_err(|e| format!("Failed to move file: {e}"))?;
    drop(swap);
    durable::sync_name(to, replaced.is_some());
    if let Some(old) = replaced {
        forget_key(&old);
    }
    Ok(())
}

// ── boot: temp wipe and the plaintext sweep ─────────────────────────────────

/// Empty `data_dir()/temp`, where the recorder, the mic test, pasted images and
/// video posters stage plaintext and the archive viewer keeps its sealed copies.
/// An entry this process still uses (an open archive view) is spared: the node can
/// restart inside a running app, and the first start of a process finds none held.
pub fn wipe_temp_dir() {
    let Ok(dir) = crate::identity::data_dir() else { return };
    let temp = dir.join("temp");
    let Ok(entries) = std::fs::read_dir(&temp) else { return };
    for entry in entries.flatten() {
        if is_held_in_temp(&entry.file_name().to_string_lossy()) {
            continue;
        }
        erase_tree(&entry.path());
    }
}

fn temp_holds() -> &'static Mutex<HashSet<String>> {
    static HOLDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    HOLDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Keeps the entry `name` of `data_dir()/temp` out of [`wipe_temp_dir`] until
/// [`release_in_temp`].
pub(crate) fn hold_in_temp(name: &str) {
    temp_holds().lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string());
}

pub(crate) fn release_in_temp(name: &str) {
    temp_holds().lock().unwrap_or_else(|e| e.into_inner()).remove(name);
}

pub(crate) fn is_held_in_temp(name: &str) -> bool {
    temp_holds().lock().unwrap_or_else(|e| e.into_inner()).contains(name)
}

/// The name of `dir` when it is an archive viewer's folder, `data_dir()/temp/<view>`.
fn archive_view_of(dir: &Path) -> Option<String> {
    let name = dir.file_name()?.to_str()?;
    if !crate::archive::loader::is_view_name(name) {
        return None;
    }
    let temp = dir.parent()?;
    let ours = crate::identity::data_dir().ok()?.join("temp");
    let same = temp == ours
        || matches!((std::fs::canonicalize(temp), std::fs::canonicalize(&ours)), (Ok(a), Ok(b)) if a == b);
    same.then(|| name.to_string())
}

/// A new process, as far as the temp wipe can tell: nothing is held.
#[cfg(test)]
pub(crate) fn release_all_in_temp_for_test() {
    temp_holds().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Removes `path` and everything under it, a sealed file with its key row. Links are
/// unlinked, never followed: a header read through one would name another file's key.
pub(crate) fn erase_tree(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if meta.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                erase_tree(&entry.path());
            }
        }
        let _ = std::fs::remove_dir_all(path);
    } else if meta.is_file() {
        let _ = remove(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// Progress of the one-per-boot sweep that encrypts files left plaintext by an
/// older version. Polled through [`status`]; the Storage Manager line reads it.
#[derive(Clone, Copy, Debug, Default)]
pub struct AtRestStatus {
    pub total: u32,
    pub done: u32,
    pub failed: u32,
    pub running: bool,
}

static SWEEP_TOTAL: AtomicU32 = AtomicU32::new(0);
static SWEEP_DONE: AtomicU32 = AtomicU32::new(0);
static SWEEP_FAILED: AtomicU32 = AtomicU32::new(0);
static SWEEP_RUNNING: AtomicBool = AtomicBool::new(false);

pub fn status() -> AtRestStatus {
    AtRestStatus {
        total: SWEEP_TOTAL.load(Ordering::Relaxed),
        done: SWEEP_DONE.load(Ordering::Relaxed),
        failed: SWEEP_FAILED.load(Ordering::Relaxed),
        running: SWEEP_RUNNING.load(Ordering::Relaxed),
    }
}

/// Every in-flight temp shape. A dotfile is always transient here, so the sweep
/// would race the transfer that owns it.
fn is_transient(name: &str) -> bool {
    name.starts_with('.') || name.ends_with(".partial") || name.ends_with(".hfe.tmp")
}

/// Encrypt every plaintext file the app owns, one boot at a time. Each entry is
/// either a directory to scan or a single file, so a lone file at the data root
/// converts without sweeping the identity and database files beside it. Blocking:
/// callers run it in `spawn_blocking` and watch [`status`].
pub fn migrate_plaintext(targets: &[PathBuf]) {
    migrate_plaintext_before(targets, first_touch());
}

/// [`migrate_plaintext`], taking only temps modified before `cutoff` as orphans.
fn migrate_plaintext_before(targets: &[PathBuf], cutoff: SystemTime) {
    SWEEP_RUNNING.store(true, Ordering::Relaxed);
    SWEEP_TOTAL.store(0, Ordering::Relaxed);
    SWEEP_DONE.store(0, Ordering::Relaxed);
    SWEEP_FAILED.store(0, Ordering::Relaxed);

    let mut todo: Vec<PathBuf> = Vec::new();
    for target in targets {
        if target.is_file() {
            if !is_encrypted(target) {
                todo.push(target.clone());
            }
            remove_orphan_temps(target, cutoff);
            continue;
        }
        let entries = match std::fs::read_dir(target) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                hollow_log!("[HOLLOW-ATREST] could not look through a folder to protect: {e}");
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".hfe.tmp") {
                remove_orphan_temp(&entry.path(), cutoff);
                continue;
            }
            if is_transient(&name) {
                continue;
            }
            if entry.metadata().map(|m| m.is_file()).unwrap_or(false)
                && !is_encrypted(&entry.path())
            {
                todo.push(entry.path());
            }
        }
    }

    let total = todo.len() as u32;
    SWEEP_TOTAL.store(total, Ordering::Relaxed);

    let mut done = 0u32;
    let mut failed = 0u32;
    let mut since_yield = 0u64;
    for path in todo {
        match migrate_one(&path) {
            Ok(bytes) => {
                done += 1;
                since_yield += bytes;
                SWEEP_DONE.store(done, Ordering::Relaxed);
            }
            Err(e) => {
                failed += 1;
                SWEEP_FAILED.store(failed, Ordering::Relaxed);
                hollow_log!("[HOLLOW-ATREST] could not protect a file yet: {e}");
            }
        }
        if since_yield >= 8 * 1024 * 1024 {
            since_yield = 0;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    SWEEP_RUNNING.store(false, Ordering::Relaxed);
    if total > 0 {
        hollow_log!("[HOLLOW-ATREST] sweep finished: {done} of {total} protected, {failed} deferred");
    }
}

fn migrate_one(path: &Path) -> Result<u64, String> {
    migrate_one_with(path, &|| {}, &|| {})
}

/// `before_swap` runs once the copy is sealed and `in_swap` between the check and the
/// rename: where a live write can land, and where none may.
fn migrate_one_with(path: &Path, before_swap: &dyn Fn(), in_swap: &dyn Fn()) -> Result<u64, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Failed to stat file: {e}"))?;
    let (total_len, stamp) = (meta.len(), meta.modified().ok());
    let mut src = File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
    // A live handler may have replaced the file with ciphertext since the scan;
    // re-encrypting that would make it unreadable.
    if total_len >= MAGIC.len() as u64 {
        let mut magic = [0u8; 4];
        src.read_exact(&mut magic).map_err(|e| format!("Failed to read file: {e}"))?;
        if magic == MAGIC {
            return Ok(0);
        }
        src.rewind().map_err(|e| format!("Failed to seek: {e}"))?;
    }

    let (uid, fk) = mint_key()?;
    persist_key(&uid, &fk)?;
    let tmp = tmp_sibling(path, &uid);
    let mut reader = std::io::BufReader::new(src);
    // The copy replaces the only one there is.
    if let Err(e) = write_sealed_from_reader(&tmp, &uid, &fk, DEFAULT_CHUNK_SIZE, &mut reader, total_len)
        .and_then(|()| sync_temp(&tmp))
    {
        let _ = std::fs::remove_file(&tmp);
        forget_key(&uid);
        return Err(e);
    }
    drop(reader);
    before_swap();
    let swap = swap_lock();
    // Sealing takes as long as the file is big: a write that replaced it meanwhile is
    // newer than what we sealed, and stays.
    let now = std::fs::metadata(path).ok();
    let unchanged = now.as_ref().is_some_and(|m| m.len() == total_len && m.modified().ok() == stamp) && !is_encrypted(path);
    if !unchanged {
        let _ = std::fs::remove_file(&tmp);
        forget_key(&uid);
        return if now.is_none() || is_encrypted(path) { Ok(0) } else { Err("The file changed while it was being protected".to_string()) };
    }
    in_swap();
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        forget_key(&uid);
        return Err(format!("Failed to replace file: {e}"));
    }
    drop(swap);
    durable::sync_name(path, false);
    Ok(total_len)
}

/// Erase what Hollow Share left behind once it was removed: every file under
/// `shares/` (downloads, cleaned send copies, chunk temps) and the share downloads a
/// channel file left unfinished in `vault_cache/`, each with its key row. Links are
/// unlinked, never followed.
pub fn erase_retired_share_files(data_root: &Path, vault_cache: &Path) {
    let shares = data_root.join("shares");
    let mut erased = 0u32;
    if std::fs::symlink_metadata(&shares).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = std::fs::remove_file(&shares);
    } else {
        let mut dirs = vec![shares.clone()];
        let mut seen = Vec::new();
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                match entry.file_type() {
                    Ok(t) if t.is_dir() => dirs.push(path),
                    Ok(t) if t.is_file() => {
                        if remove(&path).is_ok() {
                            erased += 1;
                        }
                    }
                    _ => {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            seen.push(dir);
        }
        for dir in seen.iter().rev() {
            let _ = std::fs::remove_dir(dir);
        }
    }
    if let Ok(entries) = std::fs::read_dir(vault_cache) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let partial = name
                .strip_suffix(".partial")
                .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
            if partial && entry.file_type().is_ok_and(|t| t.is_file()) && remove(&entry.path()).is_ok() {
                erased += 1;
            }
        }
    }
    if erased > 0 {
        hollow_log!("[HOLLOW-ATREST] {erased} file(s) Hollow Share left behind erased");
    }
}

// ── unsealing what Share saved outside the data root ────────────────────────

/// The file an open handle names (device and inode, or volume and file index), how
/// many names it has, and whether it is a plain regular file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileIdent {
    dev: u64,
    ino: u64,
    links: u64,
    regular: bool,
}

/// Open `path` read-only without following a link at its last component.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // O_NONBLOCK: a FIFO planted at the path opens at once instead of holding the boot.
    OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
}

/// Open `path` read-only; a reparse point (link, junction) opens as itself.
#[cfg(windows)]
fn open_no_follow(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_no_follow(_path: &Path) -> std::io::Result<File> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no open that refuses links"))
}

/// The open refused because the path is a link.
fn is_link_refusal(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

#[cfg(unix)]
fn ident_of(file: &File) -> std::io::Result<FileIdent> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok(FileIdent { dev: m.dev(), ino: m.ino(), links: m.nlink(), regular: m.file_type().is_file() })
}

#[cfg(windows)]
fn ident_of(file: &File) -> std::io::Result<FileIdent> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    // SAFETY: all-zero is a valid value of this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call and `info` is a valid out pointer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(FileIdent {
        dev: u64::from(info.dwVolumeSerialNumber),
        ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        links: u64::from(info.nNumberOfLinks),
        regular: info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0,
    })
}

#[cfg(not(any(unix, windows)))]
fn ident_of(_file: &File) -> std::io::Result<FileIdent> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no file identity"))
}

/// The header of the file `file` reads, with its length.
fn header_from(file: &mut File) -> Result<Option<(Header, u64)>, String> {
    let len = file.metadata().map_err(|e| format!("Failed to stat file: {e}"))?.len();
    if len < HEADER_LEN {
        return Ok(None);
    }
    let mut buf = [0u8; HEADER_LEN as usize];
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("Failed to seek: {e}"))?;
    file.read_exact(&mut buf).map_err(|e| format!("Failed to read header: {e}"))?;
    Ok(parse_header(&buf).map(|h| (h, len)))
}

/// The key `uid` names, `Ok(None)` only when every database the ring reads holds none:
/// a database that cannot be read is an error, never a missing key.
fn held_key(uid: &[u8; 16]) -> Result<Option<FileKey>, String> {
    if let Some(fk) = ring_key(uid) {
        return Ok(Some(fk));
    }
    ensure_ready()?;
    let stores = ring().read().map_err(|e| format!("Key ring lock poisoned: {e}"))?.stores.clone();
    for s in &stores {
        if let Some((key, nonce)) = MessageStore::lease(&s.db_path, &s.passphrase)?.load_file_key(uid)? {
            return Ok(Some(FileKey { key: Zeroizing::new(key), nonce }));
        }
    }
    Ok(None)
}

/// What a share download's path held when its note was written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoteUid {
    /// A sealed file keyed by this id: only that file is ever unsealed or erased there.
    Sealed([u8; 16]),
    /// Nothing of ours (no file in a folder that is there, a link, a folder, plaintext).
    Nothing,
    /// Unreadable now (its folder missing, as on a drive not mounted): judged later
    /// without a noted key.
    Unknown,
}

/// What `path` holds for a share note, read without following a link.
pub(crate) fn uid_to_note(path: &Path) -> NoteUid {
    match std::fs::symlink_metadata(path) {
        Ok(m) if !m.file_type().is_file() => return NoteUid::Nothing,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && folder_is_there(path) => return NoteUid::Nothing,
        Err(_) => return NoteUid::Unknown,
    }
    let Ok(mut file) = open_no_follow(path) else { return NoteUid::Unknown };
    match header_from(&mut file) {
        Ok(Some((h, _))) => NoteUid::Sealed(h.uid),
        Ok(None) => NoteUid::Nothing,
        Err(_) => NoteUid::Unknown,
    }
}

fn folder_is_there(path: &Path) -> bool {
    path.parent().is_some_and(|d| std::fs::metadata(d).is_ok_and(|m| m.is_dir()))
}

/// A noted file, opened once and judged on that handle, with the key that opens it.
struct Noted {
    file: File,
    ident: FileIdent,
    header: Header,
    len: u64,
    key: FileKey,
}

/// What one start made of one noted path. Only `Done` forgets a key.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Unsealed, or erased with its key.
    Done,
    /// Nothing there is ours to unseal, now or on a later start: the note goes.
    Forget(&'static str),
    /// Its folder is not there (a drive or share not mounted): kept, not counted.
    Away,
    /// Failed this time: kept and counted, forgotten after `UNSEAL_TRIES` starts.
    Retry(String),
}

/// Starts a noted path may fail on before its note goes; the file and key stay.
const UNSEAL_TRIES: u32 = 5;

/// A noted path with nothing at it: gone for good while its folder is there.
fn missing(path: &Path) -> Verdict {
    if folder_is_there(path) { Verdict::Forget("nothing is there") } else { Verdict::Away }
}

/// The key ids the sealed files under the data root carry, walked at most once per
/// start and only once a note reaches a key that needs judging.
struct RootUids<'a> {
    root: &'a Path,
    walked: Option<Result<HashSet<[u8; 16]>, String>>,
}

impl<'a> RootUids<'a> {
    fn new(root: &'a Path) -> Self {
        RootUids { root, walked: None }
    }

    #[cfg(test)]
    fn known(uids: HashSet<[u8; 16]>) -> RootUids<'static> {
        RootUids { root: Path::new(""), walked: Some(Ok(uids)) }
    }

    fn carries(&mut self, uid: &[u8; 16]) -> Result<bool, String> {
        let root = self.root;
        match self.walked.get_or_insert_with(|| uids_under(root)) {
            Ok(uids) => Ok(uids.contains(uid)),
            Err(e) => Err(e.clone()),
        }
    }
}

/// Open a noted path for unsealing, or the verdict when it may not be. Only the file
/// the note bound (`noted_uid`, when the note could read one) qualifies; refused for
/// good: a link, a folder or other special file, plaintext, a file with a second name
/// (a hard link can reach a file inside the data root), one no key opens, and one
/// whose key a file inside the data root also carries.
fn open_noted(path: &Path, noted_uid: Option<&[u8; 16]>, root: &mut RootUids) -> Result<Noted, Verdict> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => return Err(Verdict::Forget("a folder is there")),
        // A Windows junction opens only as a folder, which the open below cannot do.
        Ok(m) if m.file_type().is_symlink() => return Err(Verdict::Forget("a link is there")),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing(path)),
        Err(e) => return Err(Verdict::Retry(format!("Failed to stat file: {e}"))),
    }
    let mut file = match open_no_follow(path) {
        Ok(f) => f,
        Err(e) if is_link_refusal(&e) => return Err(Verdict::Forget("a link is there")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing(path)),
        Err(e) => return Err(Verdict::Retry(format!("Failed to open file: {e}"))),
    };
    let ident = ident_of(&file).map_err(|e| Verdict::Retry(format!("Failed to stat file: {e}")))?;
    if !ident.regular {
        return Err(Verdict::Forget("no regular file is there"));
    }
    if ident.links != 1 {
        return Err(Verdict::Forget("the file has another name, which may lie inside the data root"));
    }
    let (header, len) = header_from(&mut file).map_err(Verdict::Retry)?.ok_or(Verdict::Forget("the file is not sealed"))?;
    if noted_uid.is_some_and(|u| *u != header.uid) {
        return Err(Verdict::Forget("another file than the noted download is there"));
    }
    let key = held_key(&header.uid).map_err(Verdict::Retry)?.ok_or(Verdict::Forget("no key opens the file"))?;
    if root.carries(&header.uid).map_err(Verdict::Retry)? {
        return Err(Verdict::Forget("a file inside the data root carries the same key"));
    }
    Ok(Noted { file, ident, header, len, key })
}

/// `path` still names the one-named regular file `ident` names.
fn still_names(path: &Path, ident: &FileIdent) -> bool {
    open_no_follow(path)
        .and_then(|f| ident_of(&f))
        .is_ok_and(|now| now.dev == ident.dev && now.ino == ident.ino && now.links == 1 && now.regular)
}

/// The key ids of every sealed file under `root`, and of the file each link there names
/// (a root file moved out with a link left behind is still one); folders behind links
/// are not entered. An error when a folder or file there cannot be read: what it hides
/// may carry a noted file's key.
fn uids_under(root: &Path) -> Result<HashSet<[u8; 16]>, String> {
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut uids = HashSet::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if gone(&e) && dir != root => continue,
            Err(e) => return Err(format!("Failed to list a folder in the data root: {e}")),
        };
        for entry in entries {
            let entry = entry.map_err(|e| format!("Failed to list a folder in the data root: {e}"))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| format!("Failed to stat a file in the data root: {e}"))?;
            let opened = if kind.is_dir() {
                dirs.push(path);
                continue;
            } else if kind.is_file() {
                open_no_follow(&path)
            } else if kind.is_symlink() {
                match std::fs::metadata(&path) {
                    Ok(m) if m.is_file() => File::open(&path),
                    Ok(_) => continue,
                    Err(e) if gone(&e) || is_link_refusal(&e) => continue,
                    Err(e) => Err(e),
                }
            } else {
                continue;
            };
            let mut file = match opened {
                Ok(f) => f,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(format!("Failed to open a file in the data root: {e}")),
            };
            if let Some((h, _)) = header_from(&mut file)? {
                uids.insert(h.uid);
            }
        }
    }
    Ok(uids)
}

/// The one temp an unseal of the file keyed `uid` writes beside it: short, so a name
/// near the filesystem's limit still unseals.
fn unseal_temp_name(uid: &[u8; 16]) -> String {
    format!(".hollow-unseal-{}.tmp", hex::encode(uid))
}

fn is_unseal_temp(name: &str) -> bool {
    name.strip_prefix(".hollow-unseal-")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|tag| tag.len() == 32 && tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// A plaintext temp only its owner reads while it fills.
fn create_private(path: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|e| format!("Failed to create file: {e}"))
}

/// Give `out` the permission bits of `like` (unix only; Windows keeps the folder's ACL).
fn keep_mode(out: &File, like: &File) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = like.metadata() {
            let _ = out.set_permissions(std::fs::Permissions::from_mode(m.permissions().mode() & 0o777));
        }
    }
    #[cfg(not(unix))]
    let _ = (out, like);
}

/// Decrypt a noted sealed file to plaintext under its own name and destroy its key row.
/// The bytes and the key come from one handle opened without following a link; the
/// swap happens only while the path still names that file. Any other verdict leaves
/// the sealed file and its key row as they were.
fn unseal_in_place(path: &Path, noted_uid: Option<&[u8; 16]>, root: &mut RootUids, before_swap: &dyn Fn()) -> Verdict {
    let Noted { mut file, ident, header: h, len, key } = match open_noted(path, noted_uid, root) {
        Ok(noted) => noted,
        Err(verdict) => return verdict,
    };
    let tmp = path.with_file_name(unseal_temp_name(&h.uid));
    // An earlier run's temp: unlinked, a link included, never followed.
    let _ = std::fs::remove_file(&tmp);
    let mut out = match create_private(&tmp) {
        Ok(out) => out,
        Err(e) => return Verdict::Retry(e),
    };
    if let Err(e) = decrypt_to(&mut file, &h, len, &key, &mut out) {
        drop(out);
        let _ = std::fs::remove_file(&tmp);
        return Verdict::Retry(e);
    }
    before_swap();
    let _swap = swap_lock();
    if !still_names(path, &ident) {
        drop(out);
        let _ = std::fs::remove_file(&tmp);
        return Verdict::Retry("The file changed while it was being unsealed".to_string());
    }
    keep_mode(&out, &file);
    drop((out, file));
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Verdict::Retry(format!("Failed to replace file: {e}"));
    }
    forget_key(&h.uid);
    Verdict::Done
}

/// Erase a noted unfinished download with its key row, judged as [`unseal_in_place`]
/// judges a file.
fn erase_unfinished(path: &Path, noted_uid: Option<&[u8; 16]>, root: &mut RootUids, before_unlink: &dyn Fn()) -> Verdict {
    let Noted { file, ident, header, .. } = match open_noted(path, noted_uid, root) {
        Ok(noted) => noted,
        Err(verdict) => return verdict,
    };
    before_unlink();
    let _swap = swap_lock();
    if !still_names(path, &ident) {
        return Verdict::Retry("The file changed while it was being erased".to_string());
    }
    drop(file);
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Verdict::Forget("nothing is there"),
        Err(e) => return Verdict::Retry(format!("Failed to delete file: {e}")),
    }
    forget_key(&header.uid);
    Verdict::Done
}

/// `path` lies under `root`, as written or once both resolve.
fn lies_under(path: &Path, root: &Path) -> bool {
    if path.starts_with(root) {
        return true;
    }
    let resolved = |p: &Path| std::fs::canonicalize(p).ok();
    match (path.parent().and_then(resolved), resolved(root)) {
        (Some(dir), Some(root)) => dir.starts_with(root),
        _ => false,
    }
}

/// Remove the temps an unseal that died mid-way left in `dirs`; links are unlinked,
/// never followed.
fn remove_unseal_temps(dirs: &HashSet<PathBuf>) {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let leftover = is_unseal_temp(&entry.file_name().to_string_lossy())
                && entry.file_type().is_ok_and(|t| t.is_file() || t.is_symlink());
            if leftover {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Unseal what Hollow Share downloaded into folders outside the data root, as its
/// rows noted them before they were dropped, so the user's files stay readable once
/// no key row is left for them; an unfinished download there is erased with its key.
/// Inside the root the share folder's own sweep and the content folders' keys apply.
/// A path whose folder is not there stays noted; one that fails stays noted for
/// `UNSEAL_TRIES` starts.
pub fn unseal_retired_share_downloads(data_root: &Path, db_path: &str, passphrase: &str) {
    let Ok(store) = MessageStore::lease(db_path, passphrase) else { return };
    let noted = store.share_unseals_pending();
    drop(store);
    let with_store = |act: &dyn Fn(&MessageStore) -> Result<(), String>| {
        if let Ok(store) = MessageStore::lease(db_path, passphrase) {
            let _ = act(&store);
        }
    };
    let forget = |path: &str| with_store(&|s| s.forget_share_unseal(path));
    let (outside, inside): (Vec<_>, Vec<_>) = noted.into_iter().partition(|n| !lies_under(Path::new(&n.path), data_root));
    for note in inside {
        forget(&note.path);
    }
    if outside.is_empty() {
        return;
    }
    remove_unseal_temps(&outside.iter().filter_map(|n| Path::new(&n.path).parent().map(Path::to_path_buf)).collect());
    let mut root = RootUids::new(data_root);
    let (mut done, mut deferred, mut away) = (0u32, 0u32, 0u32);
    for note in outside {
        let p = Path::new(&note.path);
        let verdict = if note.partial {
            erase_unfinished(p, note.uid.as_ref(), &mut root, &|| {})
        } else {
            unseal_in_place(p, note.uid.as_ref(), &mut root, &|| {})
        };
        match verdict {
            Verdict::Done => {
                done += 1;
                forget(&note.path);
            }
            Verdict::Forget(why) => {
                hollow_log!("[HOLLOW-ATREST] a share download is left as it is: {why}");
                forget(&note.path);
            }
            Verdict::Away => away += 1,
            Verdict::Retry(e) if note.tries + 1 >= UNSEAL_TRIES => {
                hollow_log!("[HOLLOW-ATREST] a share download stays sealed, given up after {UNSEAL_TRIES} starts: {e}");
                forget(&note.path);
            }
            Verdict::Retry(e) => {
                deferred += 1;
                hollow_log!("[HOLLOW-ATREST] a share download stays sealed until the next start: {e}");
                with_store(&|s| s.retry_share_unseal(&note.path));
            }
        }
    }
    hollow_log!("[HOLLOW-ATREST] share downloads: {done} done, {deferred} deferred, {away} away");
}

/// Drop every registered database and the keys loaded from it, so the next read or
/// write re-registers from whatever `messages.db` holds now. Used after an import
/// replaces the file: a ring that outlived its database would hand out keys for
/// rows that no longer exist.
pub fn forget_stores() {
    if let Ok(mut guard) = ring().write() {
        guard.stores.clear();
        guard.keys.clear();
    }
}

/// The uid in a file's header, or `None` for a legacy plaintext file.
pub(crate) fn uid_of(path: &Path) -> Option<[u8; 16]> {
    read_header(path).ok().flatten().map(|(h, _)| h.uid)
}

#[cfg(test)]
pub(crate) fn key_row_exists_for_test(uid: &[u8; 16]) -> bool {
    let stores = ring().read().ok().map(|g| g.stores.clone()).unwrap_or_default();
    stores.iter().any(|s| {
        MessageStore::open(&s.db_path, &s.passphrase)
            .and_then(|st| st.load_file_keys())
            .map(|rows| rows.iter().any(|(u, _, _)| u == uid))
            .unwrap_or(false)
    })
}

/// The RAW ring, with no reload: what `lookup_key` would find without going back
/// to the database.
#[cfg(test)]
pub(crate) fn key_in_ring_for_test(uid: &[u8; 16]) -> bool {
    ring_key(uid).is_some()
}

/// Test seam: [`Writer::create`]'s header write fails as `kind` would (a full disk).
#[cfg(test)]
pub(crate) fn fail_header_write_for_test(kind: Option<std::io::ErrorKind>) {
    *header_failure().lock().unwrap_or_else(|p| p.into_inner()) = kind;
}

#[cfg(test)]
fn header_failure() -> &'static std::sync::Mutex<Option<std::io::ErrorKind>> {
    static F: std::sync::OnceLock<std::sync::Mutex<Option<std::io::ErrorKind>>> = std::sync::OnceLock::new();
    F.get_or_init(Default::default)
}

#[cfg(test)]
fn header_failure_for_test() -> Option<std::io::ErrorKind> {
    *header_failure().lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    if let Ok(mut g) = ring().write() {
        g.keys.clear();
        g.stores.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ring and the sweep counters are process-global; share the harness lock
    /// so a `cargo test` thread pool cannot interleave two rings.
    fn guard() -> std::sync::MutexGuard<'static, ()> {
        crate::node::resolver::test_lock()
    }

    struct Fixture {
        _dir: crate::test_tmp::TestDir,
        root: PathBuf,
        db: String,
    }

    fn fixture() -> Fixture {
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let db = root.join("messages.db").to_string_lossy().to_string();
        reset_for_test();
        init(&db, &"7a".repeat(32)).expect("init ring");
        Fixture { _dir: dir, root, db }
    }

    /// A sweep cutoff after every temp a test writes, so each counts as an orphan.
    fn later() -> SystemTime {
        SystemTime::now() + Duration::from_secs(3600)
    }

    fn body(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn at_rest_round_trip_empty_small_and_multi_chunk() {
        let _g = guard();
        let f = fixture();
        for len in [0usize, 1, 1024 * 1024, 3_670_016] {
            let p = f.root.join(format!("blob{len}.bin"));
            let data = body(len);
            write_all(&p, &data).expect("write");
            assert!(is_encrypted(&p), "len {len} must land encrypted");
            assert_eq!(plaintext_len(&p).expect("len"), len as u64, "len {len}");
            assert_eq!(read_all(&p).expect("read"), data, "len {len} round trip");
        }
    }

    #[test]
    fn at_rest_range_reads_cross_chunk_borders() {
        let _g = guard();
        let f = fixture();
        let p = f.root.join("ranged.bin");
        let data = body(700_000);
        let mut w = Writer::create(&p, 262_144, data.len() as u64).expect("create");
        let cs = 262_144usize;
        for idx in 0..data.len().div_ceil(cs) {
            let hi = ((idx + 1) * cs).min(data.len());
            w.write_chunk(idx as u32, &data[idx * cs..hi]).expect("chunk");
        }
        drop(w);
        for border in [0u64, 262_144, 524_288] {
            for delta in [-3i64, -1, 0, 1, 3] {
                let off = (border as i64 + delta).max(0) as u64;
                for len in [1usize, 7, 262_144, 300_000] {
                    let got = read_range(&p, off, len).expect("range");
                    let end = ((off as usize) + len).min(data.len());
                    assert_eq!(got, &data[off as usize..end], "offset {off} len {len}");
                }
            }
        }
    }

    #[test]
    fn at_rest_tamper_in_any_chunk_is_detected() {
        let _g = guard();
        let f = fixture();
        let p = f.root.join("tamper.bin");
        let data = body(3_000_000);
        write_all(&p, &data).expect("write");
        let pristine = std::fs::read(&p).expect("raw");
        let cs = DEFAULT_CHUNK_SIZE as u64;
        for idx in [0u64, 1, 2] {
            let mut raw = pristine.clone();
            let at = (HEADER_LEN + idx * (cs + TAG_LEN) + 5) as usize;
            raw[at] ^= 0x40;
            std::fs::write(&p, &raw).expect("rewrite");
            assert!(read_all(&p).is_err(), "a flipped byte in chunk {idx} must fail the read");
            assert!(read_range(&p, idx * cs, 16).is_err(), "chunk {idx} range must fail");
            let other = if idx == 0 { 2 } else { 0 };
            assert!(
                read_range(&p, other * cs, 16).is_ok(),
                "an untouched chunk still reads while chunk {idx} is damaged",
            );
        }
    }

    #[test]
    fn at_rest_truncation_is_detected() {
        let _g = guard();
        let f = fixture();
        let p = f.root.join("trunc.bin");
        let data = body(2_500_000);
        write_all(&p, &data).expect("write");
        let raw = std::fs::read(&p).expect("raw");

        let last_chunk = (data.len() as u64 % DEFAULT_CHUNK_SIZE as u64) + TAG_LEN;
        std::fs::write(&p, &raw[..raw.len() - last_chunk as usize]).expect("drop last chunk");
        assert!(read_all(&p).is_err(), "dropping the final chunk must fail: the new last chunk was sealed as not-last");

        std::fs::write(&p, &raw[..raw.len() - 1]).expect("drop one byte");
        assert!(read_all(&p).is_err(), "dropping one byte must fail the tag");
    }

    #[test]
    fn at_rest_out_of_order_chunk_writes_match_sequential() {
        let _g = guard();
        let f = fixture();
        let data = body(1_100_000);
        let cs = 262_144usize;

        let seq = f.root.join("seq.bin");
        write_all(&seq, &data).expect("write all");

        let shuffled = f.root.join("shuffled.bin");
        let mut w = Writer::create(&shuffled, cs as u32, data.len() as u64).expect("create");
        let n = data.len().div_ceil(cs);
        let mut order: Vec<usize> = (0..n).collect();
        order.swap(0, n - 1);
        order.swap(1, 2);
        for idx in order {
            let hi = ((idx + 1) * cs).min(data.len());
            w.write_chunk(idx as u32, &data[idx * cs..hi]).expect("chunk");
        }
        drop(w);

        assert_eq!(read_all(&shuffled).expect("read"), data);
        assert_eq!(read_all(&seq).expect("read"), read_all(&shuffled).expect("read"));
        assert_eq!(plaintext_len(&shuffled).expect("len"), data.len() as u64);
    }

    #[test]
    fn at_rest_legacy_plaintext_passthrough_and_missing_row_refuses() {
        let _g = guard();
        let f = fixture();
        let legacy = f.root.join("legacy.bin");
        let data = body(4096);
        std::fs::write(&legacy, &data).expect("write legacy");
        assert!(!is_encrypted(&legacy));
        assert_eq!(read_all(&legacy).expect("read"), data);
        assert_eq!(read_range(&legacy, 100, 50).expect("range"), &data[100..150]);
        assert_eq!(plaintext_len(&legacy).expect("len"), data.len() as u64);

        let orphan = f.root.join("orphan.bin");
        write_all(&orphan, &data).expect("write");
        let uid = read_header(&orphan).expect("hdr").expect("encrypted").0.uid;
        forget_key(&uid);
        let err = read_all(&orphan).expect_err("a header with no key row must refuse");
        assert!(err.contains("key missing"), "got {err}");
    }

    #[test]
    fn at_rest_migration_resumes_from_every_crash_point() {
        let _g = guard();
        let f = fixture();
        let dir = f.root.join("files");
        std::fs::create_dir_all(&dir).expect("mkdir");

        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        let c = dir.join("c.bin");
        let data = body(40_000);
        for p in [&a, &b, &c] {
            std::fs::write(p, &data).expect("seed");
        }
        // Crash point 1: a temp written, no row. Crash point 2: a temp plus a row,
        // no rename. Crash point 3: already done.
        std::fs::write(tmp_sibling(&a, &[0u8; 16]), b"garbage").expect("orphan tmp");
        let (uid, fk) = mint_key().expect("key");
        persist_key(&uid, &fk).expect("row");
        write_sealed(&tmp_sibling(&b, &uid), &uid, &fk, DEFAULT_CHUNK_SIZE, &data).expect("sealed tmp");
        write_all(&c, &data).expect("already done");
        std::fs::write(dir.join(".stream_send_x.tmp"), b"in flight").expect("transient");

        // A loose file at the data root is a target in its own right: the root
        // itself is never scanned, because the identity and the database live there.
        let loose = f.root.join("custom_background.img");
        std::fs::write(&loose, &data).expect("seed the loose file");
        let keep = f.root.join("identity.key");
        std::fs::write(&keep, b"not content").expect("seed a root file");
        let loose_orphan = tmp_sibling(&loose, &[1u8; 16]);
        std::fs::write(&loose_orphan, b"garbage").expect("an orphan temp beside the loose file");

        let targets = vec![dir.clone(), loose.clone()];
        migrate_plaintext_before(&targets, later());
        assert_eq!(status().failed, 0, "nothing should fail");
        assert_eq!(status().done, 3, "a.bin, b.bin and the loose file convert; c.bin was done");
        assert!(is_encrypted(&loose), "a named single file converts");
        assert_eq!(std::fs::read(&keep).expect("root file"), b"not content", "the data root is never swept");
        assert!(!loose_orphan.exists(), "a loose file's orphan temp is swept");
        assert!(!key_row_exists_for_test(&uid), "a swept temp's own key row goes with it");
        migrate_plaintext_before(&targets, later());

        for p in [&a, &b, &c] {
            assert!(is_encrypted(p), "{p:?} converged to ciphertext");
            assert_eq!(read_all(p).expect("read"), data, "{p:?} round trips");
        }
        let temps = std::fs::read_dir(&dir).expect("files").flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".hfe.tmp")).count();
        assert_eq!(temps, 0, "no .hfe.tmp left");
        assert_eq!(
            std::fs::read(dir.join(".stream_send_x.tmp")).expect("transient survives"),
            b"in flight",
            "an in-flight dotfile is never swept",
        );
        assert!(!status().running);
    }

    #[test]
    fn at_rest_remove_deletes_key_row_and_file() {
        let _g = guard();
        let f = fixture();
        let p = f.root.join("doomed.bin");
        write_all(&p, &body(2048)).expect("write");
        let uid = read_header(&p).expect("hdr").expect("encrypted").0.uid;
        let store = MessageStore::open(&f.db, &"7a".repeat(32)).expect("open");
        assert!(store.load_file_keys().expect("rows").iter().any(|(u, _, _)| *u == uid));
        drop(store);

        remove(&p).expect("remove");
        assert!(!p.exists(), "file gone");
        let store = MessageStore::open(&f.db, &"7a".repeat(32)).expect("open");
        assert!(
            !store.load_file_keys().expect("rows").iter().any(|(u, _, _)| *u == uid),
            "the key row dies with the file",
        );
        remove(&p).expect("removing a missing file is not an error");
    }

    #[test]
    fn at_rest_migration_streams_large_files() {
        let _g = guard();
        let f = fixture();
        let dir = f.root.join("files");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let data = body(3_670_016);
        let swept = dir.join("big.bin");
        std::fs::write(&swept, &data).expect("seed");

        migrate_plaintext(std::slice::from_ref(&dir));

        let direct = f.root.join("direct.bin");
        write_all(&direct, &data).expect("write");

        let (hs, ls) = read_header(&swept).expect("hdr").expect("the sweep encrypted it");
        let (hd, ld) = read_header(&direct).expect("hdr").expect("encrypted");
        assert_eq!(hs.chunk_size, hd.chunk_size, "same chunk size");
        assert_eq!(ls, ld, "same ciphertext length");
        let n = chunk_count_from_len(ls, hs.chunk_size);
        assert_eq!(n, chunk_count_from_len(ld, hd.chunk_size), "same chunk count");
        assert_eq!(read_all(&swept).expect("read"), data, "the swept file round trips");
        for idx in 0..n as u64 {
            let off = idx * hs.chunk_size as u64;
            let take = (data.len() as u64 - off).min(hs.chunk_size as u64) as usize;
            assert_eq!(
                read_range(&swept, off, take).expect("swept chunk"),
                read_range(&direct, off, take).expect("direct chunk"),
                "chunk {idx} matches the whole-file layout",
            );
        }
    }

    #[test]
    fn at_rest_writer_refuses_a_differing_rewrite_of_a_chunk() {
        let _g = guard();
        let f = fixture();
        let p = f.root.join("rewrite.bin");
        let cs = 4096usize;
        let data = body(10_000);
        let mut w = Writer::create(&p, cs as u32, data.len() as u64).expect("create");
        for idx in 0..3u32 {
            let lo = idx as usize * cs;
            let hi = (lo + cs).min(data.len());
            w.write_chunk(idx, &data[lo..hi]).expect("first write");
        }
        w.write_chunk(1, &data[cs..2 * cs]).expect("an identical rewrite is a retransmit");

        let mut other = data[cs..2 * cs].to_vec();
        other[0] ^= 0xff;
        let err = w
            .write_chunk(1, &other)
            .expect_err("a differing rewrite reuses the key and nonce and must be refused");
        assert!(err.contains("different bytes"), "got {err}");
        drop(w);
        assert_eq!(read_all(&p).expect("read"), data, "the original chunk survives");
    }

    #[test]
    fn at_rest_lookup_after_forget_stores_reloads_from_db() {
        let _g = guard();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        reset_for_test();
        // The ring has to find its own database again from the identity alone, which
        // is all an import (or an FFI read before the node starts) leaves it.
        let id = crate::identity::load_or_create_identity().expect("identity");
        let proto = id.keypair.to_protobuf_encoding().expect("encode keypair");
        let passphrase = hex::encode(&proto[..32.min(proto.len())]);
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        init(&db, &passphrase).expect("ring");

        let p = dir.path().join("files").join("reload.bin");
        let data = body(9_000);
        write_all(&p, &data).expect("write");
        let uid = uid_of(&p).expect("header");

        forget_stores();
        assert!(!key_in_ring_for_test(&uid), "an import leaves no keys behind");
        assert_eq!(
            read_all(&p).expect("a read must reload the ring"),
            data,
            "a lookup miss reloads from the database rather than failing",
        );
    }

    #[test]
    fn at_rest_export_decrypts_to_destination() {
        let _g = guard();
        let f = fixture();
        let src = f.root.join("src.bin");
        let dest = f.root.join("out").join("copy.bin");
        let data = body(1_500_000);
        write_all(&src, &data).expect("write");
        let n = export_to(&src, &dest).expect("export");
        assert_eq!(n, data.len() as u64);
        assert_eq!(std::fs::read(&dest).expect("read export"), data);
    }

    /// A send that died mid-way leaves its staging folder; the boot sweep takes it.
    #[test]
    fn the_boot_sweep_empties_temp_folders_too() {
        let _g = guard();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", dir.path()) };
        let staged = dir.path().join("temp").join("vthumb_ab12");
        std::fs::create_dir_all(&staged).expect("staging dir");
        std::fs::write(staged.join("mid.webp"), b"plaintext poster").expect("poster");
        std::fs::write(dir.path().join("temp").join("clipboard_1.png"), b"pasted").expect("paste");

        wipe_temp_dir();

        let left: Vec<_> = std::fs::read_dir(dir.path().join("temp")).expect("temp").flatten().collect();
        assert!(left.is_empty(), "the boot sweep left {} entries", left.len());
    }

    /// Two writers replace one path while a reader reads it: every write lands, every
    /// read sees one whole file, and what stays on disk keeps its key.
    #[test]
    fn at_rest_concurrent_replaces_of_one_path_stay_readable() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("raced.bin");
        let data = body(300_000);
        write_all(&path, &data).expect("seed");
        let writing = AtomicU32::new(2);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    for _ in 0..40 {
                        write_all(&path, &data).expect("a replace beside another writer");
                    }
                    writing.fetch_sub(1, Ordering::SeqCst);
                });
            }
            s.spawn(|| {
                while writing.load(Ordering::SeqCst) > 0 {
                    assert_eq!(read_all(&path).expect("a read during replaces"), data);
                    assert_eq!(read_range(&path, 262_000, 1_000).expect("a range read during replaces"), &data[262_000..263_000]);
                }
            });
        });
        assert_eq!(read_all(&path).expect("the last write stays readable"), data);
        let rows = MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").load_file_keys().expect("rows").len();
        assert_eq!(rows, 1, "every replaced file's key row dies with it");
        let temps = std::fs::read_dir(&f.root).expect("root").flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".hfe.tmp")).count();
        assert_eq!(temps, 0, "a replace left its temp behind");
    }

    /// Many writers replacing one small file: a write's swap of the file and its key's
    /// retirement never interleave with another's, so no replaced file's key row stays.
    #[test]
    fn at_rest_concurrent_small_replaces_leave_one_key_row() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("small.bin");
        let data = body(16);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..150 {
                        write_all(&path, &data).expect("a small replace beside other writers");
                    }
                });
            }
        });
        assert_eq!(read_all(&path).expect("the last write stays readable"), data);
        let rows = MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").load_file_keys().expect("rows").len();
        assert_eq!(rows, 1, "every replaced file's key row dies with it");
    }

    /// A writer swaps a newer file in and retires the old key between a read's open
    /// and its key lookup: the read takes the newer file, never a missing key.
    #[test]
    fn at_rest_a_read_whose_key_a_swap_retired_reads_the_newer_file() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("swapped.bin");
        let (old, new) = (body(5_000), body(7_000));
        write_all(&path, &old).expect("seed");
        let swapped = std::cell::Cell::new(false);
        let lookup = |uid: &[u8; 16]| {
            if !swapped.replace(true) {
                write_all(&path, &new).expect("a swap between the open and the lookup");
            }
            lookup_key(uid)
        };
        let opened = open_for_read_with(&path, &lookup).expect("the read reopens the newer file");
        assert_eq!(read_opened(opened).expect("read"), new);
    }

    /// The push process (iOS NSE) seals a file into the shared files/ and its row into
    /// the shared messages.db; the running app's ring never saw that row.
    #[test]
    fn at_rest_a_file_another_process_sealed_reads_back() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("nse.bin");
        let data = body(10_000);
        let (uid, fk) = mint_key().expect("key");
        MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").insert_file_key(&uid, &fk.key, &fk.nonce).expect("row");
        write_sealed(&path, &uid, &fk, DEFAULT_CHUNK_SIZE, &data).expect("sealed");
        assert_eq!(read_all(&path).expect("a file another process sealed reads in the app"), data);
        assert!(key_in_ring_for_test(&uid), "the key it found stays in the ring");
    }

    /// A live write replaces a legacy plaintext file while the boot sweep seals it: the
    /// newer file stays, and the sweep's copy goes with its key.
    #[test]
    fn at_rest_a_write_during_the_sweep_is_not_reverted() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("custom.img");
        std::fs::write(&path, body(50_000)).expect("legacy plaintext");
        let new = b"the newer bytes a live handler wrote".to_vec();
        migrate_one_with(&path, &|| write_all(&path, &new).expect("a live write during the sweep"), &|| {}).expect("the sweep");
        let rows = MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").load_file_keys().expect("rows").len();
        let got = read_all(&path).expect("read");
        assert!(got == new, "the sweep sealed the OLD plaintext over a newer write ({} bytes on disk, {rows} key rows)", got.len());
        assert_eq!(rows, 1, "the sweep's own key row stays");
        let temps = std::fs::read_dir(&f.root).expect("root").flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".hfe.tmp")).count();
        assert_eq!(temps, 0, "the sweep left its temp behind");
    }

    /// A live write arriving between the sweep's check and its swap waits for the swap,
    /// then replaces the sweep's copy.
    #[test]
    fn at_rest_a_write_racing_the_sweeps_swap_waits_for_it() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("raced.img");
        std::fs::write(&path, body(50_000)).expect("legacy plaintext");
        let new = b"the newer bytes a live handler wrote".to_vec();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|s| {
            let in_swap = || {
                let (path, new, tx) = (&path, &new, tx.clone());
                s.spawn(move || {
                    write_all(path, new).expect("a live write at the swap");
                    let _ = tx.send(());
                });
                let _ = rx.recv_timeout(Duration::from_millis(500));
            };
            migrate_one_with(&path, &|| {}, &in_swap).expect("the sweep");
        });
        assert_eq!(read_all(&path).expect("read"), new, "the sweep's swap reverted a live write");
        let rows = MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").load_file_keys().expect("rows").len();
        assert_eq!(rows, 1, "the replaced copy's key row stays");
    }

    /// A loose file's orphan sweep takes only `{name}.{16 hex}.hfe.tmp`, never another
    /// file's temp that shares its prefix.
    #[test]
    fn at_rest_the_loose_orphan_sweep_spares_another_file_s_temp() {
        let _g = guard();
        let f = fixture();
        let loose = f.root.join("custom_background.img");
        write_all(&loose, &body(100)).expect("loose");
        let other = tmp_sibling(&f.root.join("custom_background.img.bak"), &[9u8; 16]);
        std::fs::write(&other, b"another file's temp").expect("other temp");
        let own = tmp_sibling(&loose, &[8u8; 16]);
        std::fs::write(&own, b"its own orphan").expect("own temp");
        migrate_plaintext_before(std::slice::from_ref(&loose), later());
        assert!(!own.exists(), "precondition: the sweep took the loose file's own orphan");
        assert!(other.exists(), "the sweep of one loose file removed another file's temp {other:?}");
    }

    /// Temps this process may still be writing are never orphans to the boot sweep,
    /// in a swept folder or beside a loose file.
    #[test]
    fn at_rest_the_sweep_spares_a_temp_this_process_is_writing() {
        let _g = guard();
        let f = fixture();
        let dir = f.root.join("files");
        std::fs::create_dir_all(&dir).expect("dir");
        let (uid, fk) = mint_key().expect("key");
        persist_key(&uid, &fk).expect("row");
        let live = tmp_sibling(&dir.join("x.bin"), &uid);
        write_sealed(&live, &uid, &fk, DEFAULT_CHUNK_SIZE, &body(100)).expect("a live write's temp");
        let loose = f.root.join("custom_background.img");
        write_all(&loose, &body(100)).expect("loose");
        let loose_live = tmp_sibling(&loose, &[7u8; 16]);
        std::fs::write(&loose_live, b"in flight").expect("loose temp");
        migrate_plaintext(&[dir.clone(), loose.clone()]);
        assert!(live.exists() && loose_live.exists(), "the sweep took a temp written after this process started");
        assert!(key_row_exists_for_test(&uid), "the sweep forgot a live write's key");
    }

    /// Removes beside replaces of the same path: a remove's unlink and its key's
    /// retirement name one file, so no key row outlives its file.
    #[test]
    fn at_rest_a_remove_beside_replaces_leaves_no_stray_row() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("removed.bin");
        let data = body(16);
        let removing = AtomicBool::new(true);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    while removing.load(Ordering::SeqCst) {
                        write_all(&path, &data).expect("a replace");
                    }
                });
            }
            s.spawn(|| {
                for _ in 0..3_000 {
                    remove(&path).expect("a remove");
                }
                removing.store(false, Ordering::SeqCst);
            });
        });
        remove(&path).expect("the last remove");
        let rows = MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").load_file_keys().expect("rows").len();
        assert_eq!(rows, 0, "a key row outlived its file");
    }

    /// A remove, a chunked create and a move each beside a replace of the same path:
    /// every key row left names a file on disk.
    #[test]
    fn at_rest_a_remove_create_or_move_beside_a_replace_leaves_no_stray_row() {
        let _g = guard();
        let f = fixture();
        let path = f.root.join("contended.bin");
        let from = f.root.join("incoming.bin");
        let data = body(16);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    for _ in 0..300 {
                        write_all(&path, &data).expect("a replace");
                    }
                });
            }
            s.spawn(|| {
                for _ in 0..300 {
                    remove(&path).expect("a remove");
                }
            });
            s.spawn(|| {
                for _ in 0..300 {
                    drop(Writer::create(&path, MIN_CHUNK_SIZE, data.len() as u64).expect("a chunked create"));
                }
            });
            s.spawn(|| {
                for _ in 0..300 {
                    write_all(&from, &data).expect("a write to move");
                    rename(&from, &path).expect("a move");
                }
            });
        });
        remove(&path).expect("the last remove");
        let rows = MessageStore::lease(&f.db, &"7a".repeat(32)).expect("store").load_file_keys().expect("rows").len();
        assert_eq!(rows, 0, "a key row outlived its file");
    }

    /// A move over a sealed file retires the replaced file's key; moving a file onto
    /// itself keeps its own.
    #[test]
    fn at_rest_a_move_over_a_sealed_file_retires_its_key() {
        let _g = guard();
        let f = fixture();
        let (from, to) = (f.root.join("a.bin"), f.root.join("b.bin"));
        write_all(&from, &body(10)).expect("from");
        write_all(&to, &body(20)).expect("to");
        let (moved, replaced) = (uid_of(&from).expect("sealed"), uid_of(&to).expect("sealed"));
        rename(&from, &to).expect("move");
        assert!(!key_row_exists_for_test(&replaced), "the replaced file's key row stayed");
        rename(&to, &to).expect("a move onto itself");
        assert!(key_row_exists_for_test(&moved) && key_in_ring_for_test(&moved), "the moved file lost its key");
        assert_eq!(read_all(&to).expect("read"), body(10));
    }

    /// Hollow Share is gone: what it kept under `shares/` (a sealed download, a cleaned
    /// send copy in its own folder, a plaintext chunk temp) is erased with its key row,
    /// the folder goes, a link is unlinked without touching its target, and in the vault
    /// cache only an unfinished share download goes.
    #[test]
    fn retired_share_files_are_erased_with_their_keys() {
        let _g = guard();
        let f = fixture();
        let shares = f.root.join("shares");
        let vault = f.root.join("vault_cache");
        std::fs::create_dir_all(shares.join("send_00ff")).unwrap();
        std::fs::create_dir_all(&vault).unwrap();
        let download = shares.join("movie.mp4");
        let copy = shares.join("send_00ff").join("holiday.mov");
        write_all(&download, &body(5000)).unwrap();
        write_all(&copy, &body(700)).unwrap();
        std::fs::write(shares.join(".send_0123_4.tmp"), b"chunk").unwrap();
        let uids = [uid_of(&download).unwrap(), uid_of(&copy).unwrap()];
        let partial = vault.join(format!("{}.partial", "ab".repeat(32)));
        let cached = vault.join("kept.mp4");
        write_all(&partial, &body(10)).unwrap();
        write_all(&cached, &body(10)).unwrap();
        let partial_uid = uid_of(&partial).unwrap();
        let outside = f.root.join("elsewhere.txt");
        std::fs::write(&outside, b"the user's file").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, shares.join("link.txt")).unwrap();

        erase_retired_share_files(&f.root, &vault);

        assert!(!shares.exists(), "shares/ survived");
        for uid in uids.iter().chain([&partial_uid]) {
            assert!(!key_row_exists_for_test(uid) && !key_in_ring_for_test(uid), "a share file's key outlived it");
        }
        assert!(!partial.exists(), "an unfinished share download stayed in the vault cache");
        assert_eq!(read_all(&cached).unwrap(), body(10), "a vault file was touched");
        assert_eq!(std::fs::read(&outside).unwrap(), b"the user's file", "a link was followed");
    }

    /// HOL-SEC-270: a share download saved to a folder the user picked is unsealed in
    /// place with its key row gone, so it stays readable once the share rows are; an
    /// unfinished one there is erased with its key. Inside the data root nothing is
    /// unsealed, a link is never followed, a plaintext file is left alone, and a file
    /// that cannot be unsealed stays sealed with its key and is tried again.
    #[test]
    fn share_downloads_outside_the_root_are_unsealed_in_place() {
        let _g = guard();
        let f = fixture();
        let pass = "7a".repeat(32);
        let root = f.root.join("root");
        let picked = f.root.join("Downloads");
        std::fs::create_dir_all(root.join("files")).unwrap();
        std::fs::create_dir_all(&picked).unwrap();
        let note = |p: &Path, partial: bool| {
            MessageStore::lease(&f.db, &pass).unwrap().note_share_unseal_for_test(&p.to_string_lossy(), partial);
        };
        let noted = || -> Vec<String> {
            MessageStore::lease(&f.db, &pass).unwrap().share_unseals_pending().into_iter().map(|n| n.path).collect()
        };
        let download = picked.join("movie.mp4");
        write_all(&download, &body(70_000)).unwrap();
        let download_uid = uid_of(&download).unwrap();
        let inside = root.join("files").join("kept.bin");
        write_all(&inside, &body(10)).unwrap();
        let partial = picked.join(format!("{}.partial", "cd".repeat(32)));
        write_all(&partial, &body(10)).unwrap();
        let partial_uid = uid_of(&partial).unwrap();
        let users = picked.join("notes.txt");
        std::fs::write(&users, b"the user's own").unwrap();
        for (p, is_partial) in [(&download, false), (&inside, false), (&partial, true), (&users, false)] {
            note(p, is_partial);
        }
        assert!(!noted().contains(&users.to_string_lossy().to_string()), "a plaintext file was noted for unsealing");
        // A path read as unknown when noted is still judged at the start.
        MessageStore::lease(&f.db, &pass).unwrap().note_share_unseal_unbound_for_test(&users.to_string_lossy(), false);
        #[cfg(unix)]
        let (link, target) = {
            let target = f.root.join("target.bin");
            write_all(&target, &body(10)).unwrap();
            let link = picked.join("link.bin");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            MessageStore::lease(&f.db, &pass).unwrap().note_share_unseal_unbound_for_test(&link.to_string_lossy(), false);
            (link, target)
        };

        unseal_retired_share_downloads(&root, &f.db, &pass);

        assert_eq!(std::fs::read(&download).unwrap(), body(70_000), "a share download stayed sealed");
        assert!(!key_row_exists_for_test(&download_uid), "an unsealed file kept its key row");
        assert!(!partial.exists() && !key_row_exists_for_test(&partial_uid), "an unfinished download stayed");
        assert!(is_encrypted(&inside) && read_all(&inside).unwrap() == body(10), "a file inside the data root was unsealed");
        assert_eq!(std::fs::read(&users).unwrap(), b"the user's own", "a plaintext file was touched");
        #[cfg(unix)]
        {
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "a link was replaced");
            assert!(is_encrypted(&target), "a link was followed");
        }
        assert!(noted().is_empty(), "a handled download stayed noted: {:?}", noted());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = picked.join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            let stuck = locked.join("song.flac");
            write_all(&stuck, &body(5000)).unwrap();
            let stuck_uid = uid_of(&stuck).unwrap();
            note(&stuck, false);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
            let writable = std::fs::File::create(locked.join("probe")).is_ok();
            unseal_retired_share_downloads(&root, &f.db, &pass);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
            if !writable {
                assert!(is_encrypted(&stuck) && key_row_exists_for_test(&stuck_uid), "a failed unseal lost the file's key");
                assert_eq!(noted(), vec![stuck.to_string_lossy().to_string()], "a failed unseal was forgotten");
                unseal_retired_share_downloads(&root, &f.db, &pass);
            }
            assert_eq!(std::fs::read(&stuck).unwrap(), body(5000), "the next start did not unseal it");
            assert!(!key_row_exists_for_test(&stuck_uid) && noted().is_empty());
        }
    }

    // ---- REVIEW2 proof tests (HOL-SEC-270 fix round, Nov 28). Paste inside
    // `mod tests` of rust/hollow_core/src/node/at_rest.rs. ----

    /// R2-1: a hard link at a noted share path to a sealed file INSIDE the data root
    /// passes the regular-file check, so the boot unseal decrypts the root file's
    /// plaintext into the picked folder and destroys the root file's key row.
    #[test]
    fn review2_a_hard_link_at_a_noted_path_keeps_a_root_file_sealed_and_keyed() {
        let _g = guard();
        let f = fixture();
        let pass = "7a".repeat(32);
        let root = f.root.join("root");
        let picked = f.root.join("Downloads");
        std::fs::create_dir_all(root.join("files")).unwrap();
        std::fs::create_dir_all(&picked).unwrap();
        let secret = root.join("files").join("secret.jpg");
        write_all(&secret, &body(5000)).unwrap();
        let noted_path = picked.join("movie.mp4");
        std::fs::hard_link(&secret, &noted_path).unwrap();
        MessageStore::lease(&f.db, &pass).unwrap().note_share_unseal_for_test(&noted_path.to_string_lossy(), false);

        unseal_retired_share_downloads(&root, &f.db, &pass);

        let leaked = std::fs::read(&noted_path).map(|b| b == body(5000)).unwrap_or(false);
        assert!(!leaked, "a root file's plaintext was written outside the data root");
        assert!(read_all(&secret).is_ok(), "a file inside the data root lost its key through a link outside it");
    }

    /// R2-2: the same through a noted unfinished download: `remove` unlinks the link and
    /// forgets the key of the root file it shares an inode with.
    #[test]
    fn review2_a_hard_link_at_a_noted_partial_keeps_a_root_file_keyed() {
        let _g = guard();
        let f = fixture();
        let pass = "7a".repeat(32);
        let root = f.root.join("root");
        let picked = f.root.join("Downloads");
        std::fs::create_dir_all(root.join("files")).unwrap();
        std::fs::create_dir_all(&picked).unwrap();
        let secret = root.join("files").join("secret.jpg");
        write_all(&secret, &body(5000)).unwrap();
        let partial = picked.join(format!("{}.partial", "cd".repeat(32)));
        std::fs::hard_link(&secret, &partial).unwrap();
        MessageStore::lease(&f.db, &pass).unwrap().note_share_unseal_for_test(&partial.to_string_lossy(), true);

        unseal_retired_share_downloads(&root, &f.db, &pass);

        assert!(read_all(&secret).is_ok(), "a file inside the data root lost its key through a link outside it");
    }


    /// R2-3: a share download whose name is near the filesystem's name limit (Share kept
    /// names "at any length a filesystem takes") never unseals: the temp name adds 29 bytes,
    /// so the create fails on every start and the file stays sealed for good.
    #[cfg(unix)]
    #[test]
    fn review2_a_long_named_share_download_is_unsealed() {
        let _g = guard();
        let f = fixture();
        let pass = "7a".repeat(32);
        let root = f.root.join("root");
        let picked = f.root.join("Downloads");
        std::fs::create_dir_all(root.join("files")).unwrap();
        std::fs::create_dir_all(&picked).unwrap();
        let download = picked.join(format!("{}.mp4", "a".repeat(240)));
        // Share wrote `{root_hash}.partial` and renamed it to the final name (no temp).
        let partial = picked.join(format!("{}.partial", "cd".repeat(32)));
        write_all(&partial, &body(5000)).unwrap();
        rename(&partial, &download).unwrap();
        MessageStore::lease(&f.db, &pass).unwrap().note_share_unseal_for_test(&download.to_string_lossy(), false);

        unseal_retired_share_downloads(&root, &f.db, &pass);

        assert_eq!(std::fs::read(&download).unwrap(), body(5000), "a long-named share download stayed sealed");
    }

    // ---- t7-share3: the picked-folder unseal judges one handle (HOL-SEC-270 round 3) ----

    /// A picked folder beside a data root holding one sealed content file, and the
    /// helpers every unseal test below uses.
    struct Picked {
        root: PathBuf,
        dir: PathBuf,
        secret: PathBuf,
    }

    fn picked(f: &Fixture) -> Picked {
        let root = f.root.join("root");
        let dir = f.root.join("Downloads");
        std::fs::create_dir_all(root.join("files")).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let secret = root.join("files").join("secret.jpg");
        write_all(&secret, &body(5000)).unwrap();
        Picked { root, dir, secret }
    }

    fn note_for_test(f: &Fixture, p: &Path, partial: bool) {
        MessageStore::lease(&f.db, &"7a".repeat(32)).unwrap().note_share_unseal_for_test(&p.to_string_lossy(), partial);
    }

    fn noted_for_test(f: &Fixture) -> Vec<String> {
        MessageStore::lease(&f.db, &"7a".repeat(32)).unwrap().share_unseals_pending().into_iter().map(|n| n.path).collect()
    }

    /// A byte copy of a root file carries the root file's key id: unsealing it would
    /// forget the key the root file still needs.
    #[test]
    fn a_noted_copy_of_a_root_file_keeps_the_root_file_s_key() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let copy = pk.dir.join("photo.jpg");
        std::fs::copy(&pk.secret, &copy).unwrap();
        note_for_test(&f, &copy, false);
        let partial = pk.dir.join(format!("{}.partial", "ab".repeat(32)));
        std::fs::copy(&pk.secret, &partial).unwrap();
        note_for_test(&f, &partial, true);

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        assert_eq!(read_all(&pk.secret).unwrap(), body(5000), "a root file lost its key through a copy outside the root");
        assert!(is_encrypted(&copy) && partial.exists(), "a copy of a root file was unsealed or erased");
        assert!(noted_for_test(&f).is_empty(), "a copy of a root file stayed noted, to be judged again every start");
    }

    /// A noted file with a second name stays sealed whatever that name is, since the root
    /// walk cannot vouch for every name a file has: judged at the open (the second name
    /// is gone again by the swap) and again at the swap (a name made after the open).
    #[test]
    fn a_noted_file_with_a_second_name_stays_sealed() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let elsewhere = f.root.join("Desktop");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let second = elsewhere.join("movie.mp4");
        let download = pk.dir.join("movie.mp4");
        write_all(&download, &body(4000)).unwrap();
        let uid = uid_of(&download).unwrap();

        std::fs::hard_link(&download, &second).unwrap();
        let at_open = unseal_in_place(&download, None, &mut RootUids::known(HashSet::new()), &|| std::fs::remove_file(&second).unwrap());
        assert!(at_open != Verdict::Done && is_encrypted(&download) && key_row_exists_for_test(&uid), "a file with two names at its open was unsealed");
        let _ = std::fs::remove_file(&second);

        let at_swap = unseal_in_place(&download, None, &mut RootUids::known(HashSet::new()), &|| std::fs::hard_link(&download, &second).unwrap());
        assert!(at_swap != Verdict::Done && is_encrypted(&download) && key_row_exists_for_test(&uid), "a file named twice before its swap was unsealed");
    }

    /// The path is swapped for another file after its bytes were decrypted: nothing is
    /// renamed over the newcomer and no key goes.
    #[cfg(unix)]
    #[test]
    fn a_noted_file_swapped_during_its_unseal_is_left_alone() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let download = pk.dir.join("movie.mp4");
        write_all(&download, &body(7000)).unwrap();
        let download_uid = uid_of(&download).unwrap();
        let other = pk.dir.join("other.bin");
        write_all(&other, &body(10)).unwrap();
        let other_uid = uid_of(&other).unwrap();

        let swapped = unseal_in_place(&download, None, &mut RootUids::known(HashSet::new()), &|| std::fs::rename(&other, &download).unwrap());

        assert!(swapped != Verdict::Done, "an unseal went on after its path changed: {swapped:?}");
        assert_eq!(uid_of(&download), Some(other_uid), "the newcomer at the path was replaced");
        assert!(key_row_exists_for_test(&download_uid) && key_row_exists_for_test(&other_uid), "a key went");
        let leftovers: Vec<_> = std::fs::read_dir(&pk.dir).unwrap().flatten().filter(|e| is_unseal_temp(&e.file_name().to_string_lossy())).collect();
        assert!(leftovers.is_empty(), "the plaintext temp stayed");
    }

    /// The same for an unfinished download: the newcomer is not unlinked.
    #[cfg(unix)]
    #[test]
    fn a_noted_partial_swapped_before_its_erase_is_left_alone() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let partial = pk.dir.join(format!("{}.partial", "cd".repeat(32)));
        write_all(&partial, &body(10)).unwrap();
        let partial_uid = uid_of(&partial).unwrap();
        let other = pk.dir.join("other.bin");
        write_all(&other, &body(10)).unwrap();
        let other_uid = uid_of(&other).unwrap();

        let swapped = erase_unfinished(&partial, None, &mut RootUids::known(HashSet::new()), &|| std::fs::rename(&other, &partial).unwrap());

        assert!(swapped != Verdict::Done, "an erase went on after its path changed");
        assert_eq!(uid_of(&partial), Some(other_uid), "the newcomer at the path was erased");
        assert!(key_row_exists_for_test(&partial_uid) && key_row_exists_for_test(&other_uid), "a key went");
    }

    /// The plaintext fills a temp only its owner reads, and lands with the mode the
    /// sealed file had.
    #[cfg(unix)]
    #[test]
    fn an_unseal_temp_is_private_and_the_file_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let download = pk.dir.join("song.flac");
        write_all(&download, &body(3000)).unwrap();
        std::fs::set_permissions(&download, std::fs::Permissions::from_mode(0o640)).unwrap();
        let temp_mode = std::cell::Cell::new(None);
        let dir = pk.dir.clone();

        let done = unseal_in_place(&download, None, &mut RootUids::known(HashSet::new()), &|| {
            let temp = std::fs::read_dir(&dir).unwrap().flatten().find(|e| is_unseal_temp(&e.file_name().to_string_lossy()));
            temp_mode.set(temp.map(|t| t.metadata().unwrap().permissions().mode() & 0o777));
        });

        assert_eq!(done, Verdict::Done);
        assert_eq!(temp_mode.get(), Some(0o600), "the plaintext temp was readable by others");
        assert_eq!(std::fs::metadata(&download).unwrap().permissions().mode() & 0o777, 0o640, "the file lost its mode");
        assert_eq!(std::fs::read(&download).unwrap(), body(3000));
    }

    /// A temp an earlier start left in a noted folder goes; a file that only looks like
    /// one stays.
    #[test]
    fn an_unseal_temp_left_behind_is_swept() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let download = pk.dir.join("movie.mp4");
        write_all(&download, &body(100)).unwrap();
        note_for_test(&f, &download, false);
        let leftover = pk.dir.join(format!(".hollow-unseal-{}.tmp", "0f".repeat(16)));
        std::fs::write(&leftover, b"half a plaintext").unwrap();
        let lookalike = pk.dir.join(".hollow-unseal-notes.tmp");
        std::fs::write(&lookalike, b"the user's").unwrap();

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        assert!(!leftover.exists(), "an earlier start's plaintext temp stayed");
        assert!(lookalike.exists(), "a file that is no unseal temp was removed");
        assert_eq!(std::fs::read(&download).unwrap(), body(100));
    }

    // ---- review3 (hostile review of T7-SHARE3/4): pasted at the end of `mod tests` ----

    /// A root file moved out of the data root to a noted path before the start (a link
    /// left where it was, so Hollow still opens it there) is not seen by the root walk:
    /// it is judged a share download, decrypted to plaintext outside the root and its
    /// key forgotten.
    #[cfg(unix)]
    #[test]
    fn review3_a_root_file_moved_to_a_noted_path_keeps_its_key() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let uid = uid_of(&pk.secret).unwrap();
        let noted = pk.dir.join("photo.jpg");
        std::fs::rename(&pk.secret, &noted).unwrap();
        std::os::unix::fs::symlink(&noted, &pk.secret).unwrap();
        note_for_test(&f, &noted, false);

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        let leaked = !is_encrypted(&noted) && std::fs::read(&noted).unwrap() == body(5000);
        assert!(
            !leaked && key_row_exists_for_test(&uid),
            "a root file moved to a noted path was unsealed outside the root (plaintext {leaked}, key kept {})",
            key_row_exists_for_test(&uid),
        );
    }

    /// The same for a noted unfinished download: a root file renamed to the partial's
    /// name is erased with its key. (Reordered for share5: a note binds the file the
    /// update found at its path, so the root file arrives after the note.)
    #[test]
    fn review3_a_root_file_moved_to_a_noted_partial_is_not_erased() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let uid = uid_of(&pk.secret).unwrap();
        let partial = pk.dir.join(format!("{}.partial", "ab".repeat(32)));
        write_all(&partial, &body(10)).unwrap();
        note_for_test(&f, &partial, true);
        std::fs::rename(&pk.secret, &partial).unwrap();

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        assert!(
            partial.exists() && key_row_exists_for_test(&uid),
            "a root file renamed to a noted partial was erased (file kept {}, key kept {})",
            partial.exists(),
            key_row_exists_for_test(&uid),
        );
    }

    /// A root file the walk cannot open is skipped, not a reason to defer: a byte copy of
    /// it at a noted path then passes the key-id check.
    #[cfg(unix)]
    #[test]
    fn review3_a_root_file_the_walk_cannot_open_still_guards_its_copy() {
        use std::os::unix::fs::PermissionsExt;
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let uid = uid_of(&pk.secret).unwrap();
        let copy = pk.dir.join("photo.jpg");
        std::fs::copy(&pk.secret, &copy).unwrap();
        note_for_test(&f, &copy, false);
        std::fs::set_permissions(&pk.secret, std::fs::Permissions::from_mode(0o000)).unwrap();

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));
        std::fs::set_permissions(&pk.secret, std::fs::Permissions::from_mode(0o600)).unwrap();

        assert!(
            key_row_exists_for_test(&uid) && read_all(&pk.secret).ok() == Some(body(5000)),
            "a root file lost its key through a copy the walk could not match (copy unsealed {})",
            !is_encrypted(&copy),
        );
    }

    /// A share download on a drive that is not mounted at this start (its folder is
    /// missing) loses its note, so it stays sealed for good once the drive is back.
    #[test]
    fn review3_a_share_download_on_an_absent_drive_is_unsealed_once_it_is_back() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let drive = f.root.join("USB");
        let away = f.root.join("USB-unmounted");
        std::fs::create_dir_all(&drive).unwrap();
        let download = drive.join("movie.mp4");
        write_all(&download, &body(4000)).unwrap();
        note_for_test(&f, &download, false);

        std::fs::rename(&drive, &away).unwrap();
        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));
        std::fs::rename(&away, &drive).unwrap();
        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        assert!(
            !is_encrypted(&download),
            "a share download whose drive was absent at one start stays sealed for good (still noted {})",
            noted_for_test(&f).len(),
        );
    }

    // ---- t7-share5: notes bound to their file, the walk fails closed, notes give up ----

    fn tries_for_test(f: &Fixture) -> Vec<(String, u32)> {
        let mut out: Vec<_> = MessageStore::lease(&f.db, &"7a".repeat(32))
            .unwrap()
            .share_unseals_pending()
            .into_iter()
            .map(|n| (n.path, n.tries))
            .collect();
        out.sort();
        out
    }

    /// A noted download replaced by a root file moved out of the root (no name left
    /// there, so no walk can see it) is not the file the note bound: left sealed and keyed.
    #[test]
    fn a_noted_download_replaced_by_a_root_file_stays_sealed() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let uid = uid_of(&pk.secret).unwrap();
        let download = pk.dir.join("movie.mp4");
        write_all(&download, &body(4000)).unwrap();
        note_for_test(&f, &download, false);
        std::fs::rename(&pk.secret, &download).unwrap();

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        assert!(
            is_encrypted(&download) && key_row_exists_for_test(&uid),
            "a root file at a noted path was unsealed (sealed {}, key kept {})",
            is_encrypted(&download),
            key_row_exists_for_test(&uid),
        );
        assert!(noted_for_test(&f).is_empty(), "a path holding another file than its note's stayed noted");
    }

    /// A note binds the sealed file its path holds; a path holding nothing of ours in a
    /// folder that is there is not noted; one whose folder is missing (a drive not
    /// mounted at the update's first start) is noted without a key id, to be judged later.
    #[test]
    fn a_note_binds_the_key_of_the_file_it_names() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let pass = "7a".repeat(32);
        let download = pk.dir.join("movie.mp4");
        write_all(&download, &body(4000)).unwrap();
        let plain = pk.dir.join("notes.txt");
        std::fs::write(&plain, b"the user's own").unwrap();
        let deleted = pk.dir.join("deleted.mp4");
        let away = f.root.join("USB").join("film.mkv");
        for p in [&download, &plain, &deleted, &away] {
            note_for_test(&f, p, false);
        }
        let notes = MessageStore::lease(&f.db, &pass).unwrap().share_unseals_pending();
        let uid = |p: &Path| notes.iter().find(|n| n.path == p.to_string_lossy()).map(|n| n.uid);

        assert_eq!(uid(&download), Some(uid_of(&download)), "a sealed download was noted without its key id");
        assert_eq!(uid(&plain), None, "a plaintext file was noted");
        assert_eq!(uid(&deleted), None, "a path with no file in a folder that is there was noted");
        assert_eq!(uid(&away), Some(None), "a download on an absent drive was not noted, or noted with a key id");
    }

    /// A note that cannot succeed stops costing starts: one no key opens goes at once,
    /// even while the data root cannot be walked (the walk waits for a note that needs
    /// it); one that keeps failing goes after `UNSEAL_TRIES` starts, sealed and keyed;
    /// one whose folder is not there is kept and never counted.
    #[cfg(unix)]
    #[test]
    fn a_share_download_that_cannot_unseal_is_given_up_with_its_key_kept() {
        use std::os::unix::fs::PermissionsExt;
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let pass = "7a".repeat(32);
        let keyless = pk.dir.join("keyless.mp4");
        write_all(&keyless, &body(100)).unwrap();
        forget_key(&uid_of(&keyless).unwrap());
        let stuck = pk.dir.join("stuck.mp4");
        write_all(&stuck, &body(100)).unwrap();
        let stuck_uid = uid_of(&stuck).unwrap();
        let away = f.root.join("NAS").join("film.mkv");
        note_for_test(&f, &keyless, false);
        note_for_test(&f, &stuck, false);
        note_for_test(&f, &away, false);
        let hidden = pk.root.join("files").join("locked");
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
        let listable = std::fs::read_dir(&hidden).is_ok();

        unseal_retired_share_downloads(&pk.root, &f.db, &pass);
        let after_one = tries_for_test(&f);
        for _ in 1..UNSEAL_TRIES + 1 {
            unseal_retired_share_downloads(&pk.root, &f.db, &pass);
        }
        let after_all = tries_for_test(&f);
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o700)).unwrap();

        if listable {
            return;
        }
        let (s, a) = (stuck.to_string_lossy().to_string(), away.to_string_lossy().to_string());
        let mut want = vec![(a.clone(), 0), (s, 1)];
        want.sort();
        assert_eq!(after_one, want, "after one start: a keyless note stayed, or the failing one was not counted");
        assert_eq!(after_all, vec![(a, 0)], "a failing note outlived its tries, or an absent one was counted");
        assert!(is_encrypted(&stuck) && key_row_exists_for_test(&stuck_uid), "a given-up download lost its key");
        assert!(is_encrypted(&keyless), "a keyless download was touched");
    }

    /// The root walk counts the file each link names and fails on what it cannot read.
    #[cfg(unix)]
    #[test]
    fn the_root_walk_counts_linked_files_and_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let outside = f.root.join("elsewhere");
        std::fs::create_dir_all(outside.join("dir")).unwrap();
        let linked = outside.join("linked.bin");
        write_all(&linked, &body(10)).unwrap();
        let behind = outside.join("dir").join("behind.bin");
        write_all(&behind, &body(10)).unwrap();
        let files = pk.root.join("files");
        std::os::unix::fs::symlink(&linked, files.join("to_file")).unwrap();
        std::os::unix::fs::symlink(outside.join("dir"), files.join("to_dir")).unwrap();
        std::os::unix::fs::symlink(outside.join("nothing"), files.join("dangling")).unwrap();
        std::os::unix::fs::symlink(files.join("loop"), files.join("loop")).unwrap();

        let uids = uids_under(&pk.root).expect("a readable root");
        assert!(uids.contains(&uid_of(&pk.secret).unwrap()) && uids.contains(&uid_of(&linked).unwrap()), "a root file or a linked one was missed");
        assert!(!uids.contains(&uid_of(&behind).unwrap()), "a folder behind a link was entered");

        std::fs::set_permissions(&pk.secret, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::File::open(&pk.secret).is_ok();
        let walked = uids_under(&pk.root);
        std::fs::set_permissions(&pk.secret, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(readable || walked.is_err(), "the walk passed over a root file it could not read");
    }

    /// A junction at a noted path is left alone and forgotten at once.
    #[cfg(windows)]
    #[test]
    fn a_junction_at_a_noted_path_is_left_alone() {
        let _g = guard();
        let f = fixture();
        let pk = picked(&f);
        let download = pk.dir.join("movie.mp4");
        write_all(&download, &body(100)).unwrap();
        note_for_test(&f, &download, false);
        std::fs::remove_file(&download).unwrap();
        let target = f.root.join("target_dir");
        std::fs::create_dir_all(&target).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&download)
            .arg(&target)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(made, "could not make a junction");

        unseal_retired_share_downloads(&pk.root, &f.db, &"7a".repeat(32));

        assert!(std::fs::symlink_metadata(&download).unwrap().file_type().is_symlink(), "the junction was replaced");
        assert!(target.is_dir(), "the junction's folder was touched");
        assert!(noted_for_test(&f).is_empty(), "a junction stayed noted");
    }

    /// One open handle reads any range of a sealed or a plain file, and a
    /// changed chunk fails the read rather than yielding other bytes.
    #[test]
    fn at_rest_reader_reads_any_range_through_one_handle() {
        let _g = guard();
        let f = fixture();
        let data = body(2 * DEFAULT_CHUNK_SIZE as usize + 777);
        let sealed = f.root.join("sealed.bin");
        write_all(&sealed, &data).unwrap();
        let plain = f.root.join("plain.bin");
        std::fs::write(&plain, &data).unwrap();
        for path in [&sealed, &plain] {
            let mut r = Reader::open(path).unwrap();
            assert_eq!(r.plain_len(), data.len() as u64);
            for (at, n) in [(0u64, 10usize), (DEFAULT_CHUNK_SIZE as u64 - 3, 9), (5, 3 << 20), (data.len() as u64 - 2, 2)] {
                r.seek(SeekFrom::Start(at)).unwrap();
                let want = &data[at as usize..(at as usize + n).min(data.len())];
                let mut got = vec![0u8; want.len()];
                r.read_exact(&mut got).unwrap();
                assert_eq!(got, want, "{path:?} at {at}");
            }
            assert_eq!(r.seek(SeekFrom::End(-1)).unwrap(), data.len() as u64 - 1);
            let mut tail = Vec::new();
            r.read_to_end(&mut tail).unwrap();
            assert_eq!(tail, &data[data.len() - 1..]);
            assert!(r.seek(SeekFrom::Current(-(data.len() as i64) - 1)).is_err());
        }
        let mut raw = std::fs::read(&sealed).unwrap();
        raw[HEADER_LEN as usize + DEFAULT_CHUNK_SIZE as usize + 40] ^= 1;
        std::fs::write(&sealed, &raw).unwrap();
        let mut r = Reader::open(&sealed).unwrap();
        r.seek(SeekFrom::Start(DEFAULT_CHUNK_SIZE as u64 + 5)).unwrap();
        assert!(r.read(&mut [0u8; 4]).is_err(), "a changed chunk fails");
    }

    // x1-r6: a long sealed file read in place
    /// Review rr4 F6: a sealed file reads through [`Reader`] piece by piece and by
    /// seeks, a chunk at a time, as `read_all` would whole; a legacy plain file too.
    #[test]
    fn x1_r6_reader_reads_a_sealed_file_in_place() {
        let _g = guard();
        let f = fixture();
        let data = body(3 * 1024 * 1024 + 17);
        let p = f.root.join("kept").join("ringtone").join("1_0").join("long.wav");
        write_all(&p, &data).expect("write");
        let mut r = Reader::open(&p).expect("open");
        assert_eq!(r.plain_len(), data.len() as u64);
        let mut got = Vec::new();
        let mut piece = vec![0u8; 70_001];
        loop {
            let n = r.read(&mut piece).expect("read");
            if n == 0 {
                break;
            }
            got.extend_from_slice(&piece[..n]);
        }
        assert_eq!(got, data, "a piecewise read differs from the file");
        for (to, at) in [
            (SeekFrom::Start(1024 * 1024 - 3), 1024 * 1024 - 3),
            (SeekFrom::End(-5), data.len() - 5),
            (SeekFrom::Current(-100), data.len() - 100),
            (SeekFrom::Start(0), 0),
        ] {
            assert_eq!(r.seek(to).expect("seek"), at as u64);
            let mut six = [0u8; 6];
            let n = 6.min(data.len() - at);
            r.read_exact(&mut six[..n]).expect("read after seek");
            assert_eq!(&six[..n], &data[at..at + n], "after a seek to {at}");
        }
        assert!(r.seek(SeekFrom::End(-(data.len() as i64) - 1)).is_err(), "a seek before the start");
        let sealed = r.sealed.as_ref().expect("a sealed file read as plain");
        assert!(
            sealed.held.len() <= CHUNKS_HELD && sealed.held.iter().all(|(_, c)| c.len() <= DEFAULT_CHUNK_SIZE as usize),
            "more than {CHUNKS_HELD} chunks in memory"
        );

        let legacy = f.root.join("plain.wav");
        std::fs::write(&legacy, &data[..1000]).unwrap();
        let mut r = Reader::open(&legacy).expect("open plain");
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        assert_eq!(all, &data[..1000]);
        assert_eq!(r.plain_len(), 1000);
    }

    /// Every way a content file lands puts its bytes on disk before it takes its name: the
    /// row that calls it complete survives a power cut, and nothing would ask for it again.
    /// A copy for an open archive view is dropped with the view and costs no sync.
    #[test]
    fn a_file_is_on_disk_before_it_takes_its_name() {
        use crate::storage::durable::steps::{self, Step};
        let _g = guard();
        let f = fixture();
        let landed = |name: &str, target: &str| {
            let steps = steps::take();
            let bytes = steps.iter().find(|(s, _)| *s == Step::Bytes).map(|(_, n)| n.clone()).unwrap_or_default();
            assert!(bytes.starts_with(name) && steps.len() == 2 && steps[1] == (Step::Name, target.to_string()), "{target}: {steps:?}");
        };
        let plain = f.root.join("plain.bin");
        std::fs::write(&plain, body(3000)).unwrap();
        steps::take();
        write_all(&f.root.join("a.bin"), &body(10)).unwrap();
        landed("a.bin.", "a.bin");
        write_received(&f.root.join("r.bin"), &body(10)).unwrap();
        let steps = steps::take();
        assert!(steps.len() == 2 && steps[0].0 == Step::Bytes && steps[1] == (Step::Soon, "r.bin".to_string()), "{steps:?}");
        seal_from(&plain, &f.root.join("b.bin")).unwrap();
        landed("b.bin.", "b.bin");
        migrate_one(&plain).unwrap();
        landed("plain.bin.", "plain.bin");
        rename(&f.root.join("a.bin"), &f.root.join("c.bin")).unwrap();
        landed("a.bin", "c.bin");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", &f.root) };
        let view = format!("{}{}", crate::archive::loader::VIEW_PREFIX, "0a".repeat(16));
        hold_in_temp(&view);
        std::fs::create_dir_all(f.root.join("temp").join(&view)).unwrap();
        write_all(&f.root.join("temp").join(&view).join("d.bin"), &body(10)).unwrap();
        release_in_temp(&view);
        assert_eq!(steps::take(), [], "a copy that goes with its view was synced");
    }

    /// A whole copy that landed since a file was judged cut stays.
    #[test]
    fn a_file_replaced_since_it_was_judged_cut_stays() {
        let _g = guard();
        let f = fixture();
        let p = f.root.join("a.bin");
        std::fs::write(&p, b"").unwrap();
        let judged = cut_length(&p, 10).expect("an empty file is cut");
        write_all(&p, &body(10)).unwrap();
        assert_eq!(remove_cut(&p, judged), Ok(false));
        assert_eq!((cut_length(&p, 10), read_all(&p).unwrap()), (None, body(10)));
    }

    /// A file lands only once its key row is on disk: bytes under a lost key would lie
    /// there for good, and their name would keep anyone from asking for them again.
    #[test]
    fn a_file_never_lands_before_its_key() {
        let _g = guard();
        let _watching = crate::storage::power_cut::watch();
        let f = fixture();
        let _pool = crate::storage::store_pool::enable(&f.db, &"7a".repeat(32));
        let p = f.root.join("a.bin");
        // A log just begun syncs its first page in the commit: past that one.
        write_all(&f.root.join("first.bin"), &body(10)).unwrap();
        crate::storage::power_cut::fail_syncs(&f.db, true);
        assert!(write_all(&p, &body(10)).is_err() && !p.exists(), "a file landed and its key may be lost");
        crate::storage::power_cut::fail_syncs(&f.db, false);
        write_all(&p, &body(10)).unwrap();
        assert_eq!(read_all(&p).unwrap(), body(10));
    }

    /// A second copy of a file lands over the first and a cut takes its name before the
    /// folder is synced: the first copy is back, and its key must still be there, whichever
    /// way the second landed. After that sync the first one's key is gone.
    #[test]
    fn a_lost_name_leaves_the_older_copy_readable() {
        use crate::storage::durable::steps;
        let _g = guard();
        let f = fixture();
        let p = f.root.join("a.bin");
        type Land = fn(&Path, &[u8]) -> Result<(), String>;
        let moved: Land = |p, b| {
            let from = p.with_extension("part");
            write_all(&from, b)?;
            rename(&from, p)
        };
        for land in [write_all as Land, write_received as Land, moved] {
            write_all(&p, &body(5000)).unwrap();
            let first = std::fs::read(&p).unwrap();
            let uid = read_header(&p).unwrap().unwrap().0.uid;
            // Every name on the way: a move first lands the copy it then moves.
            let (copy, there) = (f.root.join("back.bin"), std::rc::Rc::new(std::cell::Cell::new((0, 0))));
            let (back, seen) = (copy.clone(), there.clone());
            steps::before_names(Some(Box::new(move || {
                std::fs::write(&back, &first).unwrap();
                let (names, readable) = seen.get();
                seen.set((names + 1, readable + u32::from(read_all(&back).is_ok_and(|b| b == body(5000)))));
            })));
            land(&p, &body(6000)).unwrap();
            steps::before_names(None);
            let (names, readable) = there.get();
            assert!(names > 0 && readable == names, "the older copy came back without its key: {readable} of {names}");
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while lookup_key(&uid).is_some() && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(lookup_key(&uid).is_none(), "the replaced copy's key stays for good");
            assert_eq!(read_all(&p).unwrap(), body(6000));
        }
    }
}
