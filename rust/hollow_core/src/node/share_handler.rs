// Hollow Share: private, encrypted, zero-tracker file sharing built on the
// existing relay rooms and WebRTC data channel pipeline (HOLLOW_PLAN 7A).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

#[allow(unused_imports)]
use crate::hollow_log;
use crate::identity::native_identity::NativeKeypair;
use crate::storage::messages::{MessageStore, StoredShare};

use super::types::{HavenMessage, Lane, NetworkEvent, ShareEntryRef, ShareManifest, Since};
use super::ws_client::WsCommand;

// ── Constants ────────────────────────────────────────────────────────────

/// Bytes per chunk. Matches the existing 256 KiB framing in ws_stream_transfer.
pub const CHUNK_SIZE: u32 = 262_144;

/// Manifest format version (bump if hash domain or nonce derivation changes).
const MANIFEST_VERSION: u16 = 1;

/// Share link envelope version. Layout: [version:1][root_hash:32][key:32].
const LINK_VERSION: u8 = 1;

/// Most chunks a share may have (256 GiB): above any manifest the 64 MB relay frame
/// can carry, so no share that could ever travel is refused (C-FILES-06).
const MAX_SHARE_CHUNKS: u32 = 1 << 20;

impl ShareManifest {
    /// Whether the fields that size the bitmap and the partial file agree with each
    /// other: a manifest is its publisher's word, and the link pins only its hash.
    pub(crate) fn well_formed(&self) -> Result<(), &'static str> {
        if self.version != MANIFEST_VERSION {
            return Err("unknown manifest version");
        }
        if self.chunk_size != CHUNK_SIZE {
            return Err("chunk size is not the version's");
        }
        if self.total_size == 0 {
            return Err("empty share");
        }
        if self.total_size.div_ceil(CHUNK_SIZE as u64) != self.chunk_count as u64 {
            return Err("chunk count does not cover the size");
        }
        if self.chunk_count > MAX_SHARE_CHUNKS {
            return Err("more chunks than a share may have");
        }
        if self.chunk_hashes.len() != self.chunk_count as usize {
            return Err("chunk count vs hash list mismatch");
        }
        Ok(())
    }
}

/// Prefix for share swarm room IDs on the relay.
const SHARE_ROOM_PREFIX: &str = "share:";

/// URL scheme + path prefix for share links.
const LINK_SCHEME_PREFIX: &str = "hollow://share/";

// ── Link codec ───────────────────────────────────────────────────────────

/// What we extract from a `hollow://share/...` link.
#[derive(Debug, Clone)]
pub struct ShareLinkInfo {
    pub root_hash: [u8; 32],
    pub key: [u8; 32],
}

impl ShareLinkInfo {
    pub fn root_hash_hex(&self) -> String { hex::encode(self.root_hash) }
    pub fn room_id(&self) -> String { format!("{SHARE_ROOM_PREFIX}{}", self.root_hash_hex()) }
}

/// Build a share link from a root hash + key.
pub fn encode_link(root_hash: &[u8; 32], key: &[u8; 32]) -> String {
    let mut buf = Vec::with_capacity(1 + 32 + 32);
    buf.push(LINK_VERSION);
    buf.extend_from_slice(root_hash);
    buf.extend_from_slice(key);
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf);
    format!("{LINK_SCHEME_PREFIX}{b64}")
}

/// Parse a share link. Returns the root hash and decryption key, or an error.
pub fn decode_link(link: &str) -> Result<ShareLinkInfo, String> {
    let payload_b64 = link.strip_prefix(LINK_SCHEME_PREFIX)
        .ok_or_else(|| format!("Share link missing scheme '{LINK_SCHEME_PREFIX}'"))?;
    let buf = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|e| format!("Share link not valid base64url: {e}"))?;
    if buf.len() != 1 + 32 + 32 {
        return Err(format!("Share link wrong length: got {}, expected {}", buf.len(), 1 + 32 + 32));
    }
    if buf[0] != LINK_VERSION {
        return Err(format!("Unsupported share link version: {} (expected {LINK_VERSION})", buf[0]));
    }
    let mut root_hash = [0u8; 32];
    root_hash.copy_from_slice(&buf[1..33]);
    let mut key = [0u8; 32];
    key.copy_from_slice(&buf[33..65]);
    Ok(ShareLinkInfo { root_hash, key })
}

// ── Crypto helpers ───────────────────────────────────────────────────────

/// Derive the AES-256-GCM nonce for a chunk: [0;4] || chunk_index_be:8.
/// Index uniqueness guarantees nonce uniqueness for the lifetime of the key.
fn chunk_nonce(chunk_index: u32) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    let idx64: u64 = chunk_index as u64;
    nonce[4..12].copy_from_slice(&idx64.to_be_bytes());
    nonce
}

/// Encrypt one chunk of plaintext with the share's per-link key.
pub(crate) fn encrypt_chunk(key: &[u8; 32], chunk_index: u32, plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::Aead;
    use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
    let aes_key = Key::<Aes256Gcm>::from(*key);
    let cipher = Aes256Gcm::new(&aes_key);
    let nonce = chunk_nonce(chunk_index);
    let nonce = Nonce::from(nonce);
    cipher.encrypt(&nonce, plaintext)
        .map_err(|e| format!("AES-GCM encrypt chunk failed: {e}"))
}

/// Decrypt one chunk. Returns Err if the auth tag doesn't verify (wrong key
/// or tampered data).
fn decrypt_chunk(key: &[u8; 32], chunk_index: u32, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let nonce = chunk_nonce(chunk_index);
    crate::vault::pipeline::aes_decrypt(ciphertext, key, &nonce)
}

// ── Control lane ─────────────────────────────────────────────────────────
//
// The swarm room is named by the root hash, so the relay, or anyone who saw the
// room, can join it. Only the link key keeps the manifest, the have maps and the
// requests to the link's holders (claim C-24).

const CONTROL_DOMAIN: &[u8] = b"hollow-share-ctl1";

fn control_cipher(link_key: &[u8; 32]) -> Option<aes_gcm::Aes256Gcm> {
    use hmac::{Hmac, Mac};
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(link_key).ok()?;
    mac.update(CONTROL_DOMAIN);
    let key = zeroize::Zeroizing::new(mac.finalize().into_bytes());
    <aes_gcm::Aes256Gcm as aes_gcm::KeyInit>::new_from_slice(key.as_slice()).ok()
}

fn control_aad(root_hash: &str) -> Vec<u8> {
    [CONTROL_DOMAIN, b"\0", root_hash.as_bytes()].concat()
}

/// The wire bytes of a share control message, sealed under the share's link key.
pub(crate) fn seal_control(link_key: &[u8; 32], root_hash: &str, msg: &HavenMessage) -> Option<Vec<u8>> {
    use aes_gcm::aead::{Aead, Payload};
    debug_assert_eq!(msg.lane(), Lane::Share, "only share control rides the share lane");
    let plain = serde_json::to_vec(msg).ok()?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).ok()?;
    let aad = control_aad(root_hash);
    let ct = control_cipher(link_key)?
        .encrypt(aes_gcm::Nonce::from_slice(&nonce), Payload { msg: &plain, aad: &aad })
        .ok()?;
    let engine = base64::engine::general_purpose::STANDARD;
    serde_json::to_vec(&HavenMessage::ShareSealed {
        root_hash: root_hash.to_string(),
        nonce: engine.encode(nonce),
        ct: engine.encode(ct),
    })
    .ok()
}

/// The control message sealed inside a `ShareSealed` that arrived in `room`. `None`
/// unless we hold that share, the frame came through its room, the link key opens
/// it and what it holds is share control for that same share.
pub(crate) fn open_control(
    registry: &ShareRegistry,
    room: &str,
    root_hash: &str,
    nonce: &str,
    ct: &str,
) -> Option<HavenMessage> {
    use aes_gcm::aead::{Aead, Payload};
    let state = registry.get(root_hash).filter(|s| s.room_id() == room)?;
    let engine = base64::engine::general_purpose::STANDARD;
    let nonce: [u8; 12] = engine.decode(nonce).ok()?.try_into().ok()?;
    let ct = engine.decode(ct).ok()?;
    let aad = control_aad(root_hash);
    let plain = control_cipher(&state.key)?
        .decrypt(aes_gcm::Nonce::from_slice(&nonce), Payload { msg: &ct, aad: &aad })
        .ok()?;
    let msg: HavenMessage = serde_json::from_slice(&plain).ok()?;
    let inner_root = match &msg {
        HavenMessage::ShareManifestRequest { root_hash }
        | HavenMessage::ShareManifestResponse { root_hash, .. }
        | HavenMessage::ShareHave { root_hash, .. }
        | HavenMessage::ShareChunkRequest { root_hash, .. }
        | HavenMessage::ShareChunkResponse { root_hash, .. } => root_hash,
        _ => return None,
    };
    (inner_root == root_hash).then_some(msg)
}

// ── Misc helpers ─────────────────────────────────────────────────────────

/// Open a fresh MessageStore for this handler call. Returns None on failure.
/// Held only inside the call (never across `.await`) so the swarm event loop
/// future stays Send.
fn open_message_store(bundle_keypair: &NativeKeypair) -> Option<crate::storage::store_pool::StoreLease> {
    let data_dir = crate::identity::data_dir().ok()?;
    let db_path = data_dir.join("messages.db").to_string_lossy().to_string();
    let proto = bundle_keypair.to_protobuf_encoding().ok()?;
    let passphrase = hex::encode(&proto[..32.min(proto.len())]);
    MessageStore::lease(&db_path, &passphrase).ok()
}

fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Tiny extension-based MIME guess. Sufficient for share UI hints; receivers
/// don't trust this for security.
fn guess_mime_from_path(path: &str) -> String {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png"  => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif"  => "image/gif",
        "webp" => "image/webp",
        "mp4"  => "video/mp4",
        "webm" => "video/webm",
        "mkv"  => "video/x-matroska",
        "mov"  => "video/quicktime",
        "mp3"  => "audio/mpeg",
        "ogg"  => "audio/ogg",
        "wav"  => "audio/wav",
        "flac" => "audio/flac",
        "pdf"  => "application/pdf",
        "zip"  => "application/zip",
        "txt" | "log" | "md" => "text/plain",
        "json" => "application/json",
        _      => "application/octet-stream",
    }.to_string()
}

// ── Storage layout ───────────────────────────────────────────────────────

/// `~/.hollow/shares/`.
pub(crate) fn shares_dir() -> Result<PathBuf, String> {
    let data_dir = crate::identity::data_dir()
        .map_err(|e| format!("data_dir: {e}"))?;
    let dir = data_dir.join("shares");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("create shares dir: {e}"))?;
    Ok(dir)
}

fn partial_path_in(dir: &std::path::Path, root_hash_hex: &str) -> PathBuf {
    dir.join(format!("{root_hash_hex}.partial"))
}

/// Max length, in bytes, of a sanitized download file name. Most filesystems cap
/// a single component at 255; leave headroom for the " (12)" collision suffix
/// `unique_final_path` may append.
const MAX_DOWNLOAD_NAME_BYTES: usize = 200;

/// Name used when nothing usable survives sanitization.
const FALLBACK_DOWNLOAD_NAME: &str = "download";

/// SECURITY: reduce a sender-controlled manifest file name to a single, inert
/// path component.
///
/// `ShareManifest.file_name` is authored entirely by the sender, and the manifest
/// root hash is NOT a trust signal, since the sender hashes their own manifest.
/// Joining it to the download directory unchanged let a peer write anywhere the
/// process can reach: `..\..\poc.txt` walks out, and an ABSOLUTE name makes
/// `Path::join` DISCARD the base entirely, so a traversal-only filter would miss
/// it. Share-backed files under the auto-download threshold arrive with no user
/// interaction, and one landing in an OS autostart directory is code execution at
/// next login. This is the boundary that has to hold.
///
/// Rules, in order: keep only the text after the last `/` or `\` (BOTH are
/// separators on every platform here, so a Linux-minted name cannot become a
/// traversal on Windows); trim leading whitespace and trailing dots and whitespace (Windows
/// strips those at create time, so a check on the un-stripped form is bypassable);
/// reject `.` and `..`; map control characters and the Windows-illegal set to `_`,
/// including `:`, which kills drive-relative names and NTFS alternate data
/// streams; truncate on a char boundary; prefix reserved device names with `_`.
///
/// The result is always exactly one component, never empty and never `.`/`..`, so
/// `dir.join(safe_file_name(x))` is always inside `dir`.
pub(crate) fn safe_file_name(raw: &str) -> String {
    // 1. Last component only, treating both separators as separators everywhere.
    let name = raw.rsplit(['/', '\\']).next().unwrap_or(raw);

    // 2. Windows-equivalent trailing junk, and whitespace at either end.
    let name = name.trim_start().trim_end_matches(trailing_junk);

    // 3. Pure-dot components are traversal, not names.
    if name.is_empty() || name == "." || name == ".." {
        return FALLBACK_DOWNLOAD_NAME.to_string();
    }

    // 4. Neutralize control chars and everything Windows forbids in a component,
    //    plus the bidi override characters.
    let cleaned: String = name
        .chars()
        .map(|c| if unsafe_name_char(c) { '_' } else { c })
        .collect();

    // 5. Byte-cap on a char boundary (never split a multi-byte character). The cut
    //    can re-expose a trailing dot or space, and could empty the string.
    let kept = cut_name(&cleaned);

    // 6. Reserved device names, judged on the name as it is kept: a cut can leave one.
    let kept = if reserved_device_name(kept) { cut_name(&format!("_{kept}")).to_string() } else { kept.to_string() };
    if kept.is_empty() || kept == "." || kept == ".." {
        return FALLBACK_DOWNLOAD_NAME.to_string();
    }
    kept
}

/// `name` cut to [`MAX_DOWNLOAD_NAME_BYTES`] on a char boundary, trailing dots and
/// spaces trimmed after the cut.
fn cut_name(name: &str) -> &str {
    let mut end = name.len().min(MAX_DOWNLOAD_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].trim_end_matches(trailing_junk)
}

/// What a kept name never ends with: Windows strips dots and spaces at create time.
fn trailing_junk(c: char) -> bool {
    c == '.' || c.is_whitespace()
}

/// Control characters, everything Windows forbids in a component (`:` included, which
/// kills drive-relative names and NTFS alternate data streams), and the bidi overrides:
/// they are category Cf, so `is_control()` misses them, and `evil\u{202E}txt.exe`
/// renders as `evil exe.txt`.
fn unsafe_name_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        || matches!(c,
            '\u{202A}'..='\u{202E}'   // LRE/RLE/PDF/LRO/RLO
            | '\u{2066}'..='\u{2069}' // LRI/RLI/FSI/PDI
            | '\u{200E}' | '\u{200F}' // LRM/RLM
        )
}

/// A Windows device name, with or without an extension (`CON.txt` counts) and with
/// any spaces before it (`CON .txt`).
fn reserved_device_name(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL",
        "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "COM\u{b9}", "COM\u{b2}", "COM\u{b3}",
        "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        "LPT\u{b9}", "LPT\u{b2}", "LPT\u{b3}",
    ];
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    RESERVED.contains(&stem.as_str())
}

/// Whether `name`, read from a file someone else made, already is one inert path
/// component: what [`safe_file_name`] leaves as it is, at any length a filesystem takes.
pub(crate) fn is_inert_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with(trailing_junk)
        && !name.starts_with(char::is_whitespace)
        && !name.chars().any(unsafe_name_char)
        && !reserved_device_name(name)
}

fn partial_path(root_hash_hex: &str) -> Result<PathBuf, String> {
    Ok(partial_path_in(&shares_dir()?, root_hash_hex))
}

// REMOVED: `final_path_in` / `final_path`. Both built a download path from an
// extension derived from the sender-controlled `manifest.file_name`, so a name
// like `poc.\..\..\Startup\x` yields a traversal ext. Build download paths with
// `unique_final_path` instead.

// ── Bitmap (compact Have representation) ─────────────────────────────────

/// Simple bitmap. Bit i set iff we hold chunk i. Stored MSB-first within each byte.
#[derive(Clone)]
pub struct ChunkBitmap {
    bits: Vec<u8>,
    chunk_count: u32,
}

impl ChunkBitmap {
    pub fn empty(chunk_count: u32) -> Self {
        let bytes = (chunk_count as usize).div_ceil(8);
        Self { bits: vec![0u8; bytes], chunk_count }
    }

    pub fn from_bytes(bits: Vec<u8>, chunk_count: u32) -> Self {
        let needed = (chunk_count as usize).div_ceil(8);
        let mut bits = bits;
        if bits.len() < needed { bits.resize(needed, 0); } else { bits.truncate(needed); }
        let trailing = chunk_count % 8;
        if trailing > 0 && !bits.is_empty() {
            let mask = !0u8 << (8 - trailing);
            *bits.last_mut().unwrap() &= mask;
        }
        Self { bits, chunk_count }
    }

    pub fn as_bytes(&self) -> &[u8] { &self.bits }

    pub fn has(&self, idx: u32) -> bool {
        if idx >= self.chunk_count { return false; }
        let byte = (idx / 8) as usize;
        let bit  = 7 - (idx % 8) as u8;
        (self.bits[byte] >> bit) & 1 == 1
    }

    pub fn set(&mut self, idx: u32) {
        if idx >= self.chunk_count { return; }
        let byte = (idx / 8) as usize;
        let bit  = 7 - (idx % 8) as u8;
        self.bits[byte] |= 1 << bit;
    }

    pub fn count_set(&self) -> u32 {
        let mut n = 0u32;
        for b in &self.bits { n += b.count_ones(); }
        n.min(self.chunk_count)
    }

    pub fn is_complete(&self) -> bool { self.count_set() >= self.chunk_count }
}

// ── Per-share swarm state ────────────────────────────────────────────────

/// Scheduling constants.
pub const HAVE_REBROADCAST_INTERVAL: Duration = Duration::from_secs(10);
pub const CHUNK_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
pub const MAX_INFLIGHT_PER_PEER: usize = 4;
/// Speed measurement window: bytes received in the last N seconds.
const SPEED_WINDOW_SECS: f64 = 3.0;
/// Outbound seeding cap: 20 MiB/s refill with a 40 MiB burst. The coexistence
/// pause already protects real-time traffic; this only stops runaway saturation.
const SEED_REFILL_BPS: u64 = 20 * 1024 * 1024;
const SEED_BURST_BYTES: u64 = 40 * 1024 * 1024;
/// Pause share scheduling for this long after any messaging/voice traffic.
pub const COEXIST_PAUSE: Duration = Duration::from_millis(200);
/// How long a complete copy waits before dialling a peer it just met, so the
/// downloader's offer arrives first and the two dials never cross.
const SEEDER_DIAL_GRACE: Duration = Duration::from_secs(3);

/// In-memory state for one active share. Persisted projection lives in the
/// `shares` + `share_chunks` SQL tables.
pub struct ShareSwarmState {
    pub root_hash: [u8; 32],
    pub key: [u8; 32],
    pub manifest: Option<ShareManifest>,
    /// Original file extension (so we can rename .partial → .<ext> on completion).
    pub file_ext: String,
    /// Where downloaded files land. None until ShareStart provides it (or auto-rejoin loads it).
    pub save_dir: Option<PathBuf>,
    pub have: ChunkBitmap,
    /// The bytes on disk: the sparse partial while downloading, the finished file
    /// when seeding. At-rest encrypted, so it is addressed by path, not a handle.
    pub data_path: Option<PathBuf>,
    /// Open only while downloading; holds the partial's at-rest chunk layout.
    pub writer: Option<crate::node::at_rest::Writer>,
    pub seeding: bool,
    pub bytes_uploaded: u64,
    pub bytes_downloaded: u64,
    /// Per-peer Have bitmaps learned from `ShareHave` envelopes. Used by the
    /// scheduler tick to do rarest-first piece selection.
    pub peer_have: HashMap<String, ChunkBitmap>,
    /// Currently outstanding chunk requests: chunk_idx → (peer_id, requested_at).
    /// Timed out after CHUNK_REQUEST_TIMEOUT and re-requested via the scheduler.
    pub inflight: HashMap<u32, (String, Instant)>,
    /// Peers a complete copy holds its dial for, until the instant given.
    pub dial_after: HashMap<String, Instant>,
    /// When we last sent our own Have bitmap into the swarm room (`LongAgo`: due now).
    pub last_have_broadcast: Since,
    /// Sliding window of (timestamp, bytes) for speed calculation.
    pub speed_samples: Vec<(Instant, usize)>,
    /// Cached speed value (bytes/sec) recomputed each chunk arrival.
    pub speed_bps: u64,
    /// When we sent the manifest request (for timeout detection). None for seeders.
    pub manifest_requested_at: Option<Instant>,
    /// Last time we emitted a ShareSeedingChanged event (throttle to ~2s).
    pub last_seeding_emit: Instant,
    /// When true, chunks are requested in sequential order (0, 1, 2, ...)
    /// instead of rarest-first. Used for progressive video streaming where
    /// playback needs bytes from the start of the file first.
    pub sequential: bool,
    /// When true, this share is not shown in the Share tab and uses
    /// TURN-enabled ICE config for WebRTC connections.
    pub hidden: bool,
    /// Server ID for channel file shares (for grouping in Share tab).
    pub server_id: Option<String>,
    /// Context type: "channel", "dm", or None for user-initiated shares.
    pub context_type: Option<String>,
}

impl ShareSwarmState {
    pub fn root_hash_hex(&self) -> String { hex::encode(self.root_hash) }
    pub fn room_id(&self) -> String { format!("{SHARE_ROOM_PREFIX}{}", self.root_hash_hex()) }

    pub fn seeder_leecher_counts(&self) -> (u8, u8) {
        let mut seeders = 0u16;
        let mut leechers = 0u16;
        for bm in self.peer_have.values() {
            if bm.is_complete() { seeders += 1; } else { leechers += 1; }
        }
        (seeders.min(u8::MAX as u16) as u8, leechers.min(u8::MAX as u16) as u8)
    }
}

/// Registry of active share swarms keyed by root_hash hex. Owned by the
/// swarm event loop in spawn_node and passed as `&mut` to every handler —
/// matches the pattern used by file_handler / vault_ops / voice_handler.
pub type ShareRegistry = HashMap<String, ShareSwarmState>;

pub fn new_registry() -> ShareRegistry { HashMap::new() }

// ── Manifest helpers ─────────────────────────────────────────────────────

/// Compute the SHA-256 root hash of a manifest by serializing to canonical JSON
/// and hashing the bytes. The JSON form goes on the wire as
/// HavenMessage::ShareManifestResponse.manifest_b64.
pub fn manifest_root_hash(manifest_bytes: &[u8]) -> [u8; 32] {
    let h = Sha256::digest(manifest_bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&h);
    out
}

/// Build a manifest from a plaintext file on disk. Encrypts each chunk
/// transiently to compute SHA-256(ciphertext) hashes for the manifest, but
/// does NOT keep the ciphertexts — chunks are encrypted on-the-fly when served.
pub fn build_manifest_from_file(
    source_path: &str,
    key: &[u8; 32],
) -> Result<ShareManifest, String> {
    let total_size = crate::node::at_rest::plaintext_len(Path::new(source_path))?;
    if total_size == 0 {
        return Err("Cannot share an empty file".to_string());
    }
    let chunk_count_u64 = total_size.div_ceil(CHUNK_SIZE as u64);
    if chunk_count_u64 > MAX_SHARE_CHUNKS as u64 {
        return Err("This file is too large to share".to_string());
    }
    let chunk_count = chunk_count_u64 as u32;

    let file_name = std::path::Path::new(source_path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "share".to_string());
    let mime = guess_mime_from_path(source_path);

    let mut hashes: Vec<[u8; 32]> = Vec::with_capacity(chunk_count as usize);

    for idx in 0..chunk_count {
        let want = if idx == chunk_count - 1 {
            (total_size - (idx as u64) * CHUNK_SIZE as u64) as usize
        } else {
            CHUNK_SIZE as usize
        };
        let slice = crate::node::at_rest::read_range(
            Path::new(source_path),
            idx as u64 * CHUNK_SIZE as u64,
            want,
        )?;
        let ct = encrypt_chunk(key, idx, &slice)?;
        let mut h = [0u8; 32];
        h.copy_from_slice(&Sha256::digest(&ct));
        hashes.push(h);
    }

    Ok(ShareManifest {
        version: MANIFEST_VERSION,
        file_name,
        mime,
        total_size,
        chunk_size: CHUNK_SIZE,
        chunk_count,
        chunk_hashes: hashes,
        created_at: SystemTime::now().duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs()).unwrap_or(0),
        note: None,
    })
}

/// Folder-name prefix of a cleaned copy made for a chat send. The copy belongs
/// to its share, which deletes it with itself.
const SEND_COPY_PREFIX: &str = "send_";

/// What a chat send too big to go directly is shared from: a photo or video
/// is copied into `shares/` without its location and camera details
/// (C-FILES-03), in a folder of its own so the copy keeps the picked name
/// unchanged: the receiver sees it and Dart pairs the pending send with its
/// share by it. Any other file is shared from where it lies.
pub(crate) fn cleaned_send_source(source_path: &str) -> Result<String, String> {
    let path = Path::new(source_path);
    let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    if !crate::node::media_strip::strips_on_send(&ext) {
        return Ok(source_path.to_string());
    }
    let data = crate::node::media_strip::read_for_send(path)?;
    let name = path.file_name().ok_or("The file has no name")?;
    let mut tag = [0u8; 8];
    getrandom::fill(&mut tag).map_err(|e| format!("Failed to name the copy: {e}"))?;
    let dest = shares_dir()?.join(format!("{SEND_COPY_PREFIX}{}", hex::encode(tag))).join(name);
    crate::node::at_rest::write_all(&dest, &data)?;
    Ok(dest.to_string_lossy().to_string())
}

/// Every folder [`cleaned_send_source`] made, for the boot sweep's orphan temps.
pub(crate) fn send_copy_dirs() -> Vec<PathBuf> {
    let Some(entries) = shares_dir().ok().and_then(|d| std::fs::read_dir(d).ok()) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name().to_string_lossy().starts_with(SEND_COPY_PREFIX))
        .map(|e| e.path())
        .collect()
}

/// True for a cleaned copy [`cleaned_send_source`] made.
fn is_send_copy(path: &Path) -> bool {
    let (Some(dir), Ok(shares)) = (path.parent(), shares_dir()) else { return false };
    dir.parent() == Some(shares.as_path())
        && dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with(SEND_COPY_PREFIX))
}

// ── Command handlers (called from swarm.rs) ──────────────────────────────

/// Handle NodeCommand::ShareCreate.
///
/// Reads the source file to build the manifest (hash each chunk's ciphertext),
/// then stores the ORIGINAL file path — no copy. Chunks are encrypted on-the-fly
/// when peers request them.
pub async fn handle_command_share_create(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    source_path: String,
    hidden: bool,
) {
    let mut key = [0u8; 32];
    if let Err(e) = getrandom::fill(&mut key) {
        let _ = event_tx.send(NetworkEvent::ShareFailed {
            root_hash: String::new(),
            error: format!("Failed to generate share key: {e}"),
        }).await;
        return;
    }

    let manifest = match build_manifest_from_file(&source_path, &key) {
        Ok(v) => v,
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash: String::new(), error: e,
            }).await;
            return;
        }
    };

    let manifest_bytes = match serde_json::to_vec(&manifest) {
        Ok(b) => b,
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash: String::new(),
                error: format!("Manifest serialize: {e}"),
            }).await;
            return;
        }
    };
    let root_hash = manifest_root_hash(&manifest_bytes);
    let root_hash_hex = hex::encode(root_hash);
    let link = encode_link(&root_hash, &key);

    let file_ext = std::path::Path::new(&source_path)
        .extension()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let manifest_json = match serde_json::to_string(&manifest) {
        Ok(s) => s,
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash: root_hash_hex.clone(),
                error: format!("Manifest stringify: {e}"),
            }).await;
            return;
        }
    };
    let now = now_unix_secs() as i64;
    if let Some(store) = open_message_store(bundle_keypair) {
        let save_dir_str = std::path::Path::new(&source_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string());
        if let Err(e) = store.upsert_share(
            &root_hash_hex,
            &manifest.file_name,
            &file_ext,
            &manifest.mime,
            manifest.total_size,
            manifest.chunk_size,
            manifest.chunk_count,
            &manifest_json,
            &key,
            &link,
            "completed",
            true,
            Some(&source_path),
            save_dir_str.as_deref(),
            now,
            None,
            None,
        ) {
            hollow_log!("[SHARE] upsert_share failed: {e}");
        }
        let _ = store.mark_share_complete(&root_hash_hex, &source_path, now);
    }

    let mut have = ChunkBitmap::empty(manifest.chunk_count);
    for i in 0..manifest.chunk_count { have.set(i); }
    let data_path = Some(PathBuf::from(&source_path));
    let now_inst = Instant::now();
    let state = ShareSwarmState {
        root_hash,
        key,
        manifest: Some(manifest.clone()),
        file_ext,
        save_dir: Path::new(&source_path).parent().map(PathBuf::from),
        have,
        data_path,
        writer: None,
        seeding: true,
        bytes_uploaded: 0,
        bytes_downloaded: 0,
        peer_have: HashMap::new(),
        inflight: HashMap::new(),
        dial_after: HashMap::new(),
        last_have_broadcast: Since::At(now_inst),
        speed_samples: Vec::new(),
        speed_bps: 0,
        manifest_requested_at: None,
        last_seeding_emit: now_inst,
        sequential: false,
        hidden,
        server_id: None,
        context_type: None,
    };
    let room = state.room_id();
    registry.insert(root_hash_hex.clone(), state);

    let _ = ws_cmd_tx.send(WsCommand::JoinRoom { room_code: room });

    if hidden {
        let _ = event_tx.send(NetworkEvent::ShareCreatedHidden {
            root_hash: root_hash_hex,
            key_hex: hex::encode(key),
            file_name: manifest.file_name.clone(),
            total_size: manifest.total_size,
        }).await;
        return;
    }

    let _ = event_tx.send(NetworkEvent::ShareCreated {
        root_hash: root_hash_hex,
        link,
        file_name: manifest.file_name,
        total_size: manifest.total_size,
    }).await;
}

/// Handle NodeCommand::ShareOpenLink.
///
/// Pure probe: decodes the link, joins the swarm room, requests the manifest.
/// Does NOT create a DB entry or start downloading — that happens only when
/// the user presses Download (ShareStart). Creates a minimal registry entry
/// only for manifest timeout tracking.
pub async fn handle_command_share_open_link(
    registry: &mut ShareRegistry,
    _bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    link: String,
    server_id: Option<String>,
    context_type: Option<String>,
) {
    let info = match decode_link(&link) {
        Ok(i) => i,
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash: String::new(), error: e,
            }).await;
            return;
        }
    };
    let root_hash_hex = info.root_hash_hex();

    let _ = ws_cmd_tx.send(WsCommand::JoinRoom { room_code: info.room_id() });

    let request = HavenMessage::ShareManifestRequest { root_hash: root_hash_hex.clone() };
    if let Some(payload) = seal_control(&info.key, &root_hash_hex, &request) {
        let _ = ws_cmd_tx.send(WsCommand::SendToRoom {
            room_code: info.room_id(),
            data: payload,
        });
    }

    let now_inst = Instant::now();
    if !registry.contains_key(&root_hash_hex) {
        registry.insert(root_hash_hex, ShareSwarmState {
            root_hash: info.root_hash,
            key: info.key,
            manifest: None,
            file_ext: String::new(),
            save_dir: None,
            have: ChunkBitmap::empty(0),
            data_path: None,
            writer: None,
            seeding: false,
            bytes_uploaded: 0,
            bytes_downloaded: 0,
            peer_have: HashMap::new(),
            inflight: HashMap::new(),
            dial_after: HashMap::new(),
            last_have_broadcast: Since::At(now_inst),
            speed_samples: Vec::new(),
            speed_bps: 0,
            manifest_requested_at: Some(now_inst),
            last_seeding_emit: now_inst,
            sequential: false,
            hidden: server_id.is_some(),
            server_id,
            context_type,
        });
    }
}

/// Load all share rows for ShareList. Returns None (handler bails silently)
/// if the store can't be opened or the query fails.
fn load_share_rows(bundle_keypair: &NativeKeypair) -> Option<Vec<StoredShare>> {
    let store = open_message_store(bundle_keypair)?;
    match store.load_shares() {
        Ok(v) => Some(v),
        Err(e) => {
            hollow_log!("[SHARE] load_shares failed: {e}");
            None
        }
    }
}

/// Auto-clean stale/unknown entries from DB + registry.
fn cleanup_stale_share_rows(
    rows: &[StoredShare],
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
) {
    let store_cleanup = open_message_store(bundle_keypair);
    for s in rows {
        let is_stale = s.state == "stale";
        let is_orphan_unknown = s.file_name == "(unknown)" && s.state == "downloading"
            && s.chunk_count == 0 && !registry.contains_key(&s.root_hash);
        if is_stale || is_orphan_unknown {
            if let Some(ref store) = store_cleanup {
                let _ = store.delete_share(&s.root_hash);
            }
            registry.remove(&s.root_hash);
        }
    }
}

/// Clean orphaned .send_*.tmp files that aren't for any active share.
fn sweep_orphan_send_temps() {
    let Ok(dir) = shares_dir() else { return; };
    let Ok(entries_iter) = std::fs::read_dir(&dir) else { return; };
    for entry in entries_iter.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".send_") && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Project one DB row into the UI-facing ShareEntryRef, preferring live
/// registry chunk counts over the persisted estimate.
fn share_entry_from_row(s: StoredShare, registry: &ShareRegistry) -> ShareEntryRef {
    let (chunks_have, chunks_total) = if let Some(state) = registry.get(&s.root_hash) {
        (state.have.count_set(), state.have.chunk_count)
    } else {
        // Not loaded; estimate from completion state.
        let total = s.chunk_count;
        let have = if s.state == "completed" { total } else { 0 };
        (have, total)
    };
    ShareEntryRef {
        root_hash: s.root_hash,
        file_name: s.file_name,
        total_size: s.total_size,
        chunks_have,
        chunks_total,
        state: s.state,
        seeding: s.seeding,
        disk_path: s.disk_path,
        bytes_uploaded: s.bytes_uploaded,
        share_link: s.share_link,
        created_at: s.created_at,
        server_id: s.server_id,
        context_type: s.context_type,
    }
}

/// Handle NodeCommand::ShareList.
pub async fn handle_command_share_list(
    bundle_keypair: &NativeKeypair,
    registry: &mut ShareRegistry,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    let Some(rows) = load_share_rows(bundle_keypair) else { return; };
    // Auto-clean stale/unknown entries from DB + orphaned temp files.
    cleanup_stale_share_rows(&rows, registry, bundle_keypair);
    sweep_orphan_send_temps();
    let entries: Vec<ShareEntryRef> = rows.into_iter()
        .filter(|s| s.state != "stale")
        .map(|s| share_entry_from_row(s, registry))
        .collect();
    let _ = event_tx.send(NetworkEvent::ShareList { entries }).await;
}

/// Handle NodeCommand::ShareSetSeeding.
pub async fn handle_command_share_set_seeding(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: String,
    seeding: bool,
) {
    if let Some(store) = open_message_store(bundle_keypair) {
        let _ = store.set_share_seeding(&root_hash, seeding);
    }
    let room = format!("{SHARE_ROOM_PREFIX}{root_hash}");
    let bytes_uploaded = if let Some(state) = registry.get_mut(&root_hash) {
        state.seeding = seeding;
        if seeding {
            if state.data_path.is_none() {
                state.data_path = open_message_store(bundle_keypair)
                    .and_then(|store| store.load_share(&root_hash).ok().flatten())
                    .and_then(|s| s.disk_path)
                    .map(PathBuf::from)
                    .filter(|p| p.exists());
            }
            let _ = ws_cmd_tx.send(WsCommand::JoinRoom { room_code: room });
        } else {
            let _ = ws_cmd_tx.send(WsCommand::LeaveRoom { room_code: room });
        }
        state.bytes_uploaded
    } else {
        return;
    };
    let (seeders, leechers) = registry.get(&root_hash)
        .map(|s| s.seeder_leecher_counts())
        .unwrap_or((0, 0));
    let _ = event_tx.send(NetworkEvent::ShareSeedingChanged {
        root_hash, seeding, seeders, leechers, bytes_uploaded,
    }).await;
}

/// Handle NodeCommand::ShareCancel — leaves the room, drops swarm state,
/// deletes the .partial file, removes the DB entry, and notifies the UI.
/// If the share is already seeding (user opened their own link), only dismiss
/// the probe without destroying the active seed.
pub async fn handle_command_share_cancel(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: String,
) {
    if let Some(state) = registry.get(&root_hash) {
        if state.seeding {
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash, error: "Cancelled".to_string(),
            }).await;
            return;
        }
    }
    let room = format!("{SHARE_ROOM_PREFIX}{root_hash}");
    let _ = ws_cmd_tx.send(WsCommand::LeaveRoom { room_code: room });
    if let Some(mut state) = registry.remove(&root_hash) {
        state.writer = None;
    }
    if let Ok(dir) = shares_dir() {
        let partial = partial_path_in(&dir, &root_hash);
        let _ = crate::node::at_rest::remove(&partial);
    }
    if let Some(store) = open_message_store(bundle_keypair) {
        let _ = store.delete_share(&root_hash);
    }
    let _ = event_tx.send(NetworkEvent::ShareFailed {
        root_hash, error: "Cancelled".to_string(),
    }).await;
}

/// Handle NodeCommand::ShareRemove.
pub async fn handle_command_share_remove(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    root_hash: String,
    delete_file: bool,
) {
    let room = format!("{SHARE_ROOM_PREFIX}{root_hash}");
    let _ = ws_cmd_tx.send(WsCommand::LeaveRoom { room_code: room });
    registry.remove(&root_hash);
    if let Some(store) = open_message_store(bundle_keypair) {
        if let Ok(Some(s)) = store.load_share(&root_hash) {
            let disk = s.disk_path.as_deref().map(Path::new);
            // A cleaned copy is the share's own, never the user's file.
            if let Some(copy) = disk.filter(|p| is_send_copy(p)) {
                let _ = crate::node::at_rest::remove(copy);
                if let Some(dir) = copy.parent() {
                    let _ = tokio::fs::remove_dir(dir).await;
                }
            } else if delete_file {
                if let Some(p) = disk {
                    let _ = crate::node::at_rest::remove(p);
                }
                if let Ok(p) = partial_path(&root_hash) {
                    let _ = crate::node::at_rest::remove(&p);
                }
            }
        }
        let _ = store.delete_share(&root_hash);
    }
}

/// Handle NodeCommand::ShareStart — register the swarm state and let the
/// scheduler tick (run from swarm.rs) drive chunk requests.
///
/// `save_dir` overrides the default `~/.hollow/shares/` location for both the
/// in-progress `.partial` and the renamed final file. Empty string falls back
/// to the default. The chosen dir is persisted to the share row so a paused
/// download resumes to the same place after app restart.
pub async fn handle_command_share_start(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: String,
    save_dir: String,
    link: String,
    sequential: bool,
) {
    // The probe (ShareOpenLink) already cached the manifest in the registry.
    let Some(state) = registry.get(&root_hash) else {
        let _ = event_tx.send(NetworkEvent::ShareFailed {
            root_hash, error: "Open the share link first".to_string(),
        }).await;
        return;
    };
    let Some(manifest) = state.manifest.clone() else {
        let _ = event_tx.send(NetworkEvent::ShareFailed {
            root_hash, error: "Manifest not yet received".to_string(),
        }).await;
        return;
    };
    let key = state.key;
    let file_ext = state.file_ext.clone();

    // Resolve save_dir.
    // Hidden shares (channel file downloads) go to vault_cache for LRU management.
    // User-initiated shares go to ~/.hollow/shares/.
    let resolved_dir: PathBuf = if !save_dir.trim().is_empty() {
        PathBuf::from(save_dir.trim())
    } else if state.hidden {
        crate::vault::pipeline::vault_cache_dir()
    } else {
        match shares_dir() {
            Ok(d) => d,
            Err(e) => {
                let _ = event_tx.send(NetworkEvent::ShareFailed { root_hash, error: e }).await;
                return;
            }
        }
    };
    if let Err(e) = tokio::fs::create_dir_all(&resolved_dir).await {
        let _ = event_tx.send(NetworkEvent::ShareFailed {
            root_hash, error: format!("create save_dir: {e}"),
        }).await;
        return;
    }

    // Create DB entry now (deferred from open_link).
    let manifest_json = serde_json::to_string(&manifest).unwrap_or_default();
    let now = now_unix_secs() as i64;
    if let Some(store) = open_message_store(bundle_keypair) {
        let _ = store.upsert_share(
            &root_hash,
            &manifest.file_name,
            &file_ext,
            &manifest.mime,
            manifest.total_size,
            manifest.chunk_size,
            manifest.chunk_count,
            &manifest_json,
            &key,
            &link,
            "downloading",
            false,
            None,
            Some(&resolved_dir.to_string_lossy()),
            now,
            state.server_id.as_deref(),
            state.context_type.as_deref(),
        );
    }

    // Prepare the partial file. A partial an earlier run left keeps its key and its
    // chunk layout, so resuming never re-keys what is already on disk.
    let p = partial_path_in(&resolved_dir, &root_hash);
    let opened = if crate::node::at_rest::is_encrypted(&p) {
        crate::node::at_rest::Writer::open_existing(&p, manifest.total_size)
    } else {
        crate::node::at_rest::Writer::create(&p, manifest.chunk_size, manifest.total_size)
    };
    let writer = match opened {
        Ok(w) => w,
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::ShareFailed { root_hash, error: e }).await;
            return;
        }
    };

    // Update the existing registry entry to start downloading.
    let save_dir = Some(resolved_dir);
    if let Some(state) = registry.get_mut(&root_hash) {
        state.writer = Some(writer);
        state.data_path = Some(p);
        state.save_dir = save_dir;
        state.have = ChunkBitmap::empty(manifest.chunk_count);
        state.manifest_requested_at = None;
        state.sequential = sequential;
    }
    let room = format!("{SHARE_ROOM_PREFIX}{root_hash}");
    let _ = ws_cmd_tx.send(WsCommand::JoinRoom { room_code: room });

    broadcast_have(registry, ws_cmd_tx, &root_hash).await;
}

/// Re-broadcast our Have bitmap so peers know what chunks we can serve.
pub async fn broadcast_have(
    registry: &mut ShareRegistry,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    root_hash: &str,
) {
    let Some(state) = registry.get(root_hash) else { return; };
    if let Some(payload) = sealed_have(state, root_hash) {
        let _ = ws_cmd_tx.send(WsCommand::SendToRoom { room_code: state.room_id(), data: payload });
    }
}

/// Our Have bitmap for `root_hash`, sealed under the share's link key.
fn sealed_have(state: &ShareSwarmState, root_hash: &str) -> Option<Vec<u8>> {
    let bitmap_b64 = base64::engine::general_purpose::STANDARD.encode(state.have.as_bytes());
    let chunk_count = state.have.chunk_count;
    let have = HavenMessage::ShareHave { root_hash: root_hash.to_string(), bitmap_b64, chunk_count };
    seal_control(&state.key, root_hash, &have)
}

// ── Auto-rejoin on startup ───────────────────────────────────────────────

/// Called once from spawn_node after the registry is created: rebuild in-memory
/// state for every completed seeding row and rejoin its room, so chunks are
/// served immediately. Without this a restart silently kills all seeding.
pub fn auto_rejoin_seeders(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
) {
    let Some(store) = open_message_store(bundle_keypair) else { return; };
    let rows = match store.load_shares() {
        Ok(v) => v,
        Err(e) => { hollow_log!("[SHARE] auto_rejoin: load_shares failed: {e}"); return; }
    };
    let mut joined = 0usize;
    for stored in rows {
        let Some((registry_key, state)) = rebuild_seed_state(stored, &store) else { continue; };
        let room = state.room_id();
        registry.insert(registry_key, state);
        let _ = ws_cmd_tx.send(WsCommand::JoinRoom { room_code: room });
        joined += 1;
    }
    if joined > 0 {
        hollow_log!("[SHARE] auto-rejoined {joined} seeding share(s)");
    }
}

/// Rebuild the in-memory swarm state for one persisted completed+seeding row.
/// Returns None to skip the row (not a seed, corrupt fields); a missing
/// on-disk file additionally flips the row to seeding=0 / state='stale'.
fn rebuild_seed_state(
    stored: StoredShare,
    store: &MessageStore,
) -> Option<(String, ShareSwarmState)> {
    if stored.state != "completed" || !stored.seeding { return None; }
    let manifest: ShareManifest = match serde_json::from_str::<ShareManifest>(&stored.manifest_json) {
        Ok(m) if m.well_formed().is_ok() => m,
        _ => return None,
    };
    let Some(disk_path) = stored.disk_path.as_ref() else { return None; };
    if !Path::new(disk_path).exists() {
        hollow_log!("[SHARE] auto_rejoin: file missing for {} — marking stale", stored.root_hash);
        let _ = store.set_share_seeding(&stored.root_hash, false);
        let _ = store.set_share_state(&stored.root_hash, "stale");
        return None;
    }
    if stored.encryption_key.len() != 32 { return None; }
    let mut key = [0u8; 32];
    key.copy_from_slice(&stored.encryption_key);
    let mut root = [0u8; 32];
    match hex::decode(&stored.root_hash) {
        Ok(b) if b.len() == 32 => root.copy_from_slice(&b),
        _ => return None,
    }

    // Full Have bitmap (we have everything — we're a completed seed).
    let mut have = ChunkBitmap::empty(manifest.chunk_count);
    for i in 0..manifest.chunk_count { have.set(i); }

    let now_inst = Instant::now();
    let state = ShareSwarmState {
        root_hash: root,
        key,
        manifest: Some(manifest),
        file_ext: stored.file_ext,
        save_dir: stored.save_dir.map(PathBuf::from),
        have,
        data_path: Some(PathBuf::from(disk_path)),
        writer: None,
        seeding: true,
        bytes_uploaded: stored.bytes_uploaded,
        bytes_downloaded: 0,
        peer_have: HashMap::new(),
        inflight: HashMap::new(),
        dial_after: HashMap::new(),
        last_have_broadcast: Since::LongAgo,
        speed_samples: Vec::new(),
        speed_bps: 0,
        manifest_requested_at: None,
        last_seeding_emit: now_inst,
        sequential: false,
        hidden: false,
        server_id: stored.server_id,
        context_type: stored.context_type,
    };
    Some((stored.root_hash, state))
}

// ── Outbound seed bandwidth bucket ───────────────────────────────────────

/// Process-wide token bucket for share seeding bytes. Single instance owned by
/// the swarm event loop; passed by `&mut` into chunk-request handling and the
/// scheduler tick. Refills SEED_REFILL_BPS bytes/sec, capped at SEED_BURST_BYTES.
pub struct SeedBudget {
    tokens: f64,
    last_refill: Instant,
}

impl Default for SeedBudget {
    fn default() -> Self { Self::new() }
}

impl SeedBudget {
    pub fn new() -> Self {
        Self { tokens: SEED_BURST_BYTES as f64, last_refill: Instant::now() }
    }
    fn refill(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_refill).as_secs_f64();
        self.tokens = (self.tokens + dt * SEED_REFILL_BPS as f64).min(SEED_BURST_BYTES as f64);
        self.last_refill = now;
    }
    /// Consume `bytes` if available. Returns true on success, false if the
    /// caller should defer (no partial consumption).
    pub fn try_consume(&mut self, bytes: u64) -> bool {
        self.refill();
        if (bytes as f64) <= self.tokens {
            self.tokens -= bytes as f64;
            true
        } else {
            false
        }
    }
    /// Return tokens for bytes that were budgeted but never handed to the
    /// transport (chunk skipped or staging failed). Capped at the burst
    /// ceiling so refunds can't inflate the bucket past normal refill.
    fn refund(&mut self, bytes: u64) {
        self.tokens = (self.tokens + bytes as f64).min(SEED_BURST_BYTES as f64);
    }
}

// ── Scheduler tick ───────────────────────────────────────────────────────

/// Driven once per second from the swarm main loop. Three jobs: re-broadcast our
/// Have bitmap into each share room every 10s; time out in-flight chunk requests
/// older than CHUNK_REQUEST_TIMEOUT so the rarest-first picker can re-issue
/// against another peer; and pick rarest chunks not yet held or in flight and
/// request them, capped at MAX_INFLIGHT_PER_PEER.
///
/// `messaging_active` means voice or message traffic happened in the last
/// COEXIST_PAUSE window, and new chunk requests are skipped for that tick.
pub async fn tick(
    registry: &mut ShareRegistry,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    messaging_active: bool,
    webrtc_share_peers: &std::collections::HashSet<String>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &NativeKeypair,
) {
    if registry.is_empty() { return; }
    let now = Instant::now();
    let root_hashes: Vec<String> = registry.keys().cloned().collect();

    // 0. Manifest request timeout + seeding progress + stale cleanup.
    let to_remove = tick_maintenance(registry, &root_hashes, now, event_tx, bundle_keypair).await;
    for rh in &to_remove {
        // Unsubscribe from the swarm room — mirrors the cancel/remove paths.
        // Without this the WS socket stays joined to the dead share room.
        let _ = ws_cmd_tx.send(WsCommand::LeaveRoom {
            room_code: format!("{SHARE_ROOM_PREFIX}{rh}"),
        });
        registry.remove(rh);
    }

    for root_hash in root_hashes {
        if to_remove.contains(&root_hash) { continue; }
        // 1. Have rebroadcast.
        tick_rebroadcast_have(registry, ws_cmd_tx, &root_hash, now).await;

        // 2. Timeout in-flight requests.
        expire_inflight_requests(registry, &root_hash, now);

        // 3. Request missing WebRTC links + schedule new chunk requests (chunk
        // scheduling is skipped if messaging is busy, the share is a pure seed
        // with nothing to fetch, or the download hasn't started yet).
        if messaging_active { continue; }
        tick_schedule_requests(registry, ws_cmd_tx, webrtc_share_peers, event_tx, &root_hash, now).await;
    }
}

/// Tick phase 0: per-share maintenance sweep. Returns the root hashes that
/// should be dropped from the registry (manifest request timed out).
async fn tick_maintenance(
    registry: &mut ShareRegistry,
    root_hashes: &[String],
    now: Instant,
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &NativeKeypair,
) -> Vec<String> {
    let mut to_remove: Vec<String> = Vec::new();
    for rh in root_hashes {
        let Some(state) = registry.get_mut(rh) else { continue; };
        if tick_share_maintenance(state, rh, now, event_tx, bundle_keypair).await {
            to_remove.push(rh.clone());
        }
    }
    to_remove
}

/// Maintenance for one share: manifest timeout, stale-file demotion, and the
/// periodic seeding progress emit. Returns true if the share should be removed.
async fn tick_share_maintenance(
    state: &mut ShareSwarmState,
    rh: &str,
    now: Instant,
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &NativeKeypair,
) -> bool {
    // Manifest timeout: if no manifest after 10s, emit failure.
    if state.manifest.is_none() {
        if let Some(req_at) = state.manifest_requested_at {
            if now.duration_since(req_at) >= Duration::from_secs(10) {
                let _ = event_tx.send(NetworkEvent::ShareFailed {
                    root_hash: rh.to_string(),
                    error: "No seeders found".to_string(),
                }).await;
                return true;
            }
        }
        return false;
    }

    // Stale file check: if seeding but source file is gone, mark stale.
    if state.seeding && state.data_path.is_none() {
        state.seeding = false;
        if let Some(store) = open_message_store(bundle_keypair) {
            let _ = store.set_share_seeding(rh, false);
            let _ = store.set_share_state(rh, "stale");
        }
        let _ = event_tx.send(NetworkEvent::ShareSeedingChanged {
            root_hash: rh.to_string(),
            seeding: false,
            seeders: 0,
            leechers: 0,
            bytes_uploaded: state.bytes_uploaded,
        }).await;
        return false;
    }

    // Periodic seeding progress emit (~every 2s).
    if state.seeding && now.duration_since(state.last_seeding_emit) >= Duration::from_secs(2) {
        state.last_seeding_emit = now;
        let (seeders, leechers) = state.seeder_leecher_counts();
        let _ = event_tx.send(NetworkEvent::ShareSeedingChanged {
            root_hash: rh.to_string(),
            seeding: true,
            seeders,
            leechers,
            bytes_uploaded: state.bytes_uploaded,
        }).await;
    }
    false
}

/// Tick phase 1: re-broadcast our Have bitmap every HAVE_REBROADCAST_INTERVAL.
async fn tick_rebroadcast_have(
    registry: &mut ShareRegistry,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    root_hash: &str,
    now: Instant,
) {
    let do_rebroadcast = registry.get(root_hash)
        .map(|s| s.last_have_broadcast.elapsed_at(now) >= HAVE_REBROADCAST_INTERVAL)
        .unwrap_or(false);
    if !do_rebroadcast { return; }
    broadcast_have(registry, ws_cmd_tx, root_hash).await;
    if let Some(state) = registry.get_mut(root_hash) {
        state.last_have_broadcast = Since::At(now);
    }
}

/// Tick phase 2: forget in-flight chunk requests older than CHUNK_REQUEST_TIMEOUT
/// so the rarest-first picker can re-issue against another peer, and dial holds
/// that ran out.
fn expire_inflight_requests(registry: &mut ShareRegistry, root_hash: &str, now: Instant) {
    if let Some(state) = registry.get_mut(root_hash) {
        state.inflight.retain(|_, (_, requested_at)| {
            now.duration_since(*requested_at) < CHUNK_REQUEST_TIMEOUT
        });
        state.dial_after.retain(|_, at| now < *at);
    }
}

/// Tick phase 3 for one share: ask for any missing WebRTC links (seeders
/// included), then — for a share we're still downloading — pick needed chunks,
/// assign them to peers (rarest-first, capped per peer), mark them in-flight
/// and send the requests.
async fn tick_schedule_requests(
    registry: &mut ShareRegistry,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    webrtc_share_peers: &std::collections::HashSet<String>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: &str,
    now: Instant,
) {
    let (room, key, assignments) = {
        let Some(state) = registry.get(root_hash) else { return; };
        if state.peer_have.is_empty() { return; }

        // Request Share data channels for peers we know but are not connected to.
        // BEFORE the completeness guard on purpose, so a pure SEEDER asks for the
        // link too: both ends dialling is what applies the STUN-only Share config
        // symmetrically. `webrtc_share_peers` is the SHARE lane's set, not the
        // general one: a general channel proves nothing about Share reachability,
        // and treating it as if it did is how Share inherited TURN candidates.
        request_missing_webrtc_links(state, webrtc_share_peers, event_tx, now).await;

        if state.have.is_complete() { return; }
        let Some(ref manifest) = state.manifest else { return; };
        if state.writer.is_none() { return; }

        let needed = collect_needed_chunks(state, webrtc_share_peers, manifest.chunk_count);
        let assignments = assign_chunks_to_peers(needed, &state.inflight);
        (state.room_id(), state.key, assignments)
    };

    // Mark in-flight + send the requests.
    mark_chunks_inflight(registry, root_hash, &assignments, now);
    send_chunk_requests(ws_cmd_tx, &room, &key, root_hash, assignments);
}

/// Emit ShareNeedWebRtc for every known swarm peer without a SHARE data
/// channel yet (the general hollow-data channel doesn't count — see §7A).
async fn request_missing_webrtc_links(
    state: &ShareSwarmState,
    webrtc_share_peers: &std::collections::HashSet<String>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    now: Instant,
) {
    let is_hidden = state.hidden;
    for peer_id in state.peer_have.keys() {
        let held = state.dial_after.get(peer_id).is_some_and(|at| now < *at);
        if !held && !webrtc_share_peers.contains(peer_id.as_str()) {
            let _ = event_tx.send(NetworkEvent::ShareNeedWebRtc {
                peer_id: peer_id.clone(),
                hidden: is_hidden,
            }).await;
        }
    }
}

/// The chunk index window to consider this tick. Sequential mode finds the
/// lowest missing chunk and only looks ahead a limited window so we don't
/// request far-future chunks; normal mode considers everything.
fn schedule_window(state: &ShareSwarmState, chunk_count: u32) -> (u32, u32) {
    let seq_start = if state.sequential {
        (0..chunk_count).find(|&i| !state.have.has(i)).unwrap_or(chunk_count)
    } else { 0 };
    let seq_end = if state.sequential { (seq_start + 64).min(chunk_count) } else { chunk_count };
    (seq_start, seq_end)
}

/// Build (chunk_idx → Vec<peer_id_who_has_it>) for chunks we still need.
/// Rarest-first order for normal shares; sequential keeps ascending idx order.
fn collect_needed_chunks(
    state: &ShareSwarmState,
    webrtc_share_peers: &std::collections::HashSet<String>,
    chunk_count: u32,
) -> Vec<(u32, Vec<String>)> {
    let (seq_start, seq_end) = schedule_window(state, chunk_count);
    let mut needed: Vec<(u32, Vec<String>)> = Vec::with_capacity(chunk_count as usize);
    for idx in seq_start..seq_end {
        if state.have.has(idx) { continue; }
        if state.inflight.contains_key(&idx) { continue; }
        let mut owners: Vec<String> = state.peer_have.iter()
            .filter_map(|(p, bm)| {
                if bm.has(idx) && webrtc_share_peers.contains(p.as_str()) { Some(p.clone()) } else { None }
            })
            .collect();
        if !owners.is_empty() {
            owners.sort();
            needed.push((idx, owners));
        }
    }
    if !state.sequential {
        needed.sort_by_key(|(_, owners)| owners.len());
    }
    needed
}

/// Assign each needed chunk to the owning peer with the smallest backlog,
/// capping every peer at MAX_INFLIGHT_PER_PEER outstanding requests.
fn assign_chunks_to_peers(
    needed: Vec<(u32, Vec<String>)>,
    inflight: &HashMap<u32, (String, Instant)>,
) -> HashMap<String, Vec<u32>> {
    let mut assignments: HashMap<String, Vec<u32>> = HashMap::new();
    let mut per_peer_inflight: HashMap<String, usize> = HashMap::new();
    for (peer_id, _ts) in inflight.values() {
        *per_peer_inflight.entry(peer_id.clone()).or_default() += 1;
    }

    for (idx, owners) in needed {
        // Pick the owner with the smallest current backlog.
        let pick = owners.into_iter().min_by_key(|p| {
            *per_peer_inflight.get(p).unwrap_or(&0)
        });
        let Some(peer_id) = pick else { continue; };
        let backlog = per_peer_inflight.entry(peer_id.clone()).or_insert(0);
        if *backlog >= MAX_INFLIGHT_PER_PEER { continue; }
        *backlog += 1;
        assignments.entry(peer_id).or_default().push(idx);
    }
    assignments
}

/// Record the freshly assigned chunk requests as in-flight.
fn mark_chunks_inflight(
    registry: &mut ShareRegistry,
    root_hash: &str,
    assignments: &HashMap<String, Vec<u32>>,
    now: Instant,
) {
    if let Some(state_mut) = registry.get_mut(root_hash) {
        for (peer_id, indices) in assignments {
            for idx in indices {
                state_mut.inflight.insert(*idx, (peer_id.clone(), now));
            }
        }
    }
}

/// Send one ShareChunkRequest per assigned peer via direct room routing.
fn send_chunk_requests(
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    room: &str,
    link_key: &[u8; 32],
    root_hash: &str,
    assignments: HashMap<String, Vec<u32>>,
) {
    for (peer_id, indices) in assignments {
        let request = HavenMessage::ShareChunkRequest { root_hash: root_hash.to_string(), indices };
        if let Some(payload) = seal_control(link_key, root_hash, &request) {
            let _ = ws_cmd_tx.send(WsCommand::SendDirect {
                room_code: room.to_string(),
                target_peer: peer_id,
                data: payload,
            });
        }
    }
}

// ── Envelope handlers (called from swarm.rs when HavenMessage arrives) ───

pub async fn handle_envelope_share_manifest_request(
    registry: &mut ShareRegistry,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    sender_peer_id: &str,
    root_hash: String,
) {
    let Some(state) = registry.get(&root_hash) else { return; };
    let Some(ref manifest) = state.manifest else { return; };
    let Ok(bytes) = serde_json::to_vec(manifest) else { return; };
    let manifest_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let room = state.room_id();
    let response = HavenMessage::ShareManifestResponse { root_hash: root_hash.clone(), manifest_b64 };
    if let Some(payload) = seal_control(&state.key, &root_hash, &response) {
        let _ = ws_cmd_tx.send(WsCommand::SendDirect {
            room_code: room,
            target_peer: sender_peer_id.to_string(),
            data: payload,
        });
    }
}

pub async fn handle_envelope_share_manifest_response(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: String,
    manifest_b64: String,
) {
    let bytes = match base64::engine::general_purpose::STANDARD.decode(&manifest_b64) {
        Ok(b) => b,
        Err(e) => {
            hollow_log!("[SHARE] manifest b64 decode: {e}");
            return;
        }
    };
    let computed = manifest_root_hash(&bytes);
    let claimed = match hex::decode(&root_hash) {
        Ok(v) if v.len() == 32 => { let mut a=[0u8;32]; a.copy_from_slice(&v); a }
        _ => { hollow_log!("[SHARE] manifest_resp root_hash bad hex"); return; }
    };
    if computed != claimed {
        hollow_log!("[SHARE] REJECTED manifest from peer: hash mismatch ({} vs {})",
            hex::encode(computed), hex::encode(claimed));
        return;
    }
    let manifest: ShareManifest = match serde_json::from_slice(&bytes) {
        Ok(m) => m,
        Err(e) => { hollow_log!("[SHARE] manifest parse: {e}"); return; }
    };
    if let Err(why) = manifest.well_formed() {
        hollow_log!("[HOLLOW-SECURITY] Refused a share manifest for {root_hash}: {why}");
        return;
    }

    let file_ext = manifest.file_name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_string())
        .unwrap_or_default();

    // Cache manifest in-memory for the probe. DB write deferred to ShareStart. A
    // share that already holds its manifest takes no second copy: it would reset
    // the have-bitmap of a seeder or a download under way.
    if let Some(state) = registry.get_mut(&root_hash).filter(|s| s.manifest.is_none()) {
        state.manifest = Some(manifest.clone());
        state.file_ext = file_ext;
        state.have = ChunkBitmap::empty(manifest.chunk_count);
        state.manifest_requested_at = None;
    }

    let _ = event_tx.send(NetworkEvent::ShareManifestReady {
        root_hash,
        file_name: manifest.file_name,
        total_size: manifest.total_size,
        chunk_count: manifest.chunk_count,
    }).await;
}

pub async fn handle_envelope_share_have(
    registry: &mut ShareRegistry,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    sender_peer_id: &str,
    root_hash: String,
    bitmap_b64: String,
    chunk_count: u32,
) {
    let Some(state) = registry.get_mut(&root_hash) else { return; };
    // A Have is judged against the manifest's dimensions, so none is taken before
    // it: peers re-send theirs every HAVE_REBROADCAST_INTERVAL.
    if state.manifest.as_ref().is_none_or(|m| m.chunk_count != chunk_count) {
        return;
    }
    let bytes = match base64::engine::general_purpose::STANDARD.decode(&bitmap_b64) {
        Ok(b) => b,
        Err(_) => return,
    };
    let bitmap = ChunkBitmap::from_bytes(bytes, chunk_count);
    let first_sight = state.peer_have.insert(sender_peer_id.to_string(), bitmap).is_none();
    // The peer's Share-lane gate answers our dial only once it holds our Have
    // (`holds_a_link_we_serve`), and the one we sent when it joined reached it before
    // its manifest, so it was dropped. Ours goes out now, ahead of the tick's dial on
    // the same socket, instead of with the next rebroadcast. One per new peer.
    if first_sight {
        if let Some(payload) = sealed_have(state, &root_hash) {
            let _ = ws_cmd_tx.send(WsCommand::SendDirect {
                room_code: state.room_id(),
                target_peer: sender_peer_id.to_string(),
                data: payload,
            });
        }
        // Now both ends know each other at once; two dials crossing on the wire can
        // leave the app with an orphaned channel, so a complete copy lets the
        // downloader dial first.
        if state.have.is_complete() {
            state.dial_after.insert(sender_peer_id.to_string(), Instant::now() + SEEDER_DIAL_GRACE);
        }
    }
}

/// Whether `peer` opened a sealed Have in the room of a share we hold, so it holds
/// that share's link key.
pub(crate) fn holds_a_link_we_serve(registry: &ShareRegistry, peer: &str) -> bool {
    registry.values().any(|state| state.peer_have.contains_key(peer))
}

// ── Share data-channel liveness (NodeCommand handlers) ───────────────
//
// Hollow Share runs its OWN peer connection per peer from the STUN-only Share ICE
// config, and `webrtc_share_peers` is that lane's liveness set. Deliberately NOT
// the general `webrtc_peers`: that connection carries TURN, and serving chunks on
// the strength of it is how multi-GB Share payloads ended up on the relay.

/// Dart: the dedicated Share data channel to `peer_id` is open.
pub(crate) fn handle_share_peer_connected(
    peer_id: String,
    webrtc_share_peers: &mut std::collections::HashSet<String>,
) {
    hollow_log!("[SHARE] Share data channel ready for {peer_id}");
    webrtc_share_peers.insert(peer_id);
}

/// Dart: the dedicated Share data channel to `peer_id` is gone. The next tick
/// re-emits ShareNeedWebRtc for any swarm peer that's still needed, so this is
/// self-healing — there is no relay fallback to drop to, by design.
pub(crate) fn handle_share_peer_disconnected(
    peer_id: String,
    webrtc_share_peers: &mut std::collections::HashSet<String>,
) {
    hollow_log!("[SHARE] Share data channel closed for {peer_id}");
    webrtc_share_peers.remove(&peer_id);
}

/// Dart: a chunk transfer over the Share channel failed. Drop the peer from the
/// Share set — the tick re-dials and the downloader's in-flight timeout
/// re-requests the chunk. Never touches the general set (a Share hiccup must
/// not knock DM/channel files onto the WS relay).
pub(crate) fn handle_share_transfer_failed(
    transfer_id: String,
    peer_id: String,
    error: String,
    webrtc_share_peers: &mut std::collections::HashSet<String>,
) {
    hollow_log!("[SHARE] Share transfer failed: {transfer_id} to/from {peer_id}: {error}");
    webrtc_share_peers.remove(&peer_id);
}

/// Clean up a peer that left a share room. For active downloads, keeps
/// peer_have intact so the tick resumes immediately after WebRTC
/// re-establishes. For completed/seeding shares, removes the peer
/// so the seeder count stays accurate.
pub fn forget_peer(registry: &mut ShareRegistry, peer_id: &str) {
    for state in registry.values_mut() {
        state.inflight.retain(|_, (p, _)| p != peer_id);
        state.dial_after.remove(peer_id);
        if state.have.is_complete() {
            state.peer_have.remove(peer_id);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_envelope_share_chunk_request(
    registry: &mut ShareRegistry,
    seed_budget: &mut SeedBudget,
    bundle_keypair: &NativeKeypair,
    _ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    webrtc_share_peers: &std::collections::HashSet<String>,
    sender_peer_id: &str,
    root_hash: String,
    indices: Vec<u32>,
) {
    let prefer_webrtc = webrtc_share_peers.contains(sender_peer_id);
    let Some(state) = registry.get_mut(&root_hash) else { return; };
    if !state.seeding && state.have.count_set() == 0 { return; }
    let chunk_size = state.manifest.as_ref().map(|m| m.chunk_size).unwrap_or(CHUNK_SIZE);
    let total_size = state.manifest.as_ref().map(|m| m.total_size).unwrap_or(0);
    let chunk_count = state.manifest.as_ref().map(|m| m.chunk_count).unwrap_or(0);
    let key = state.key;
    let Some(path) = state.data_path.clone() else { return; };
    let bytes_served = serve_chunk_requests(
        &path, &state.have, &key, seed_budget, event_tx,
        prefer_webrtc, sender_peer_id, &root_hash, indices,
        chunk_size, total_size, chunk_count,
    ).await;
    state.bytes_uploaded += bytes_served;
    if bytes_served > 0
        && let Some(store) = open_message_store(bundle_keypair)
    {
        let _ = store.add_share_bytes_uploaded(&root_hash, bytes_served);
    }
}

/// Serve the requested chunk indices to one peer over WebRTC, respecting the
/// seed bandwidth budget. Returns the total ciphertext bytes served.
#[allow(clippy::too_many_arguments)]
async fn serve_chunk_requests(
    path: &Path,
    have: &ChunkBitmap,
    key: &[u8; 32],
    seed_budget: &mut SeedBudget,
    event_tx: &mpsc::Sender<NetworkEvent>,
    prefer_webrtc: bool,
    sender_peer_id: &str,
    root_hash: &str,
    indices: Vec<u32>,
    chunk_size: u32,
    total_size: u64,
    chunk_count: u32,
) -> u64 {
    let mut bytes_served = 0u64;
    for idx in indices {
        if idx >= chunk_count { continue; }
        if !have.has(idx) { continue; }
        // Relay-only peers never get chunks — skip BEFORE touching the budget
        // (and before the pointless read+encrypt).
        if !prefer_webrtc {
            hollow_log!("[SHARE] skip chunk for relay-only peer {sender_peer_id}");
            continue;
        }
        // Bandwidth cap: defer this chunk to a later request if we don't have
        // tokens. The peer will retry via the scheduler timeout path.
        let want = chunk_plain_len(idx, chunk_count, total_size, chunk_size);
        let budgeted = (want + 16) as u64; // ciphertext = plaintext + GCM tag
        if !seed_budget.try_consume(budgeted) {
            break;
        }
        // Read plaintext from original file, encrypt on-the-fly.
        let offset = idx as u64 * chunk_size as u64;
        let Some(buf) = read_encrypt_chunk(path, key, idx, want, offset) else {
            // Nothing handed to the transport — return the tokens.
            seed_budget.refund(budgeted);
            continue;
        };
        let ct_len = buf.len();

        let Some((transfer_id, temp_path)) = stage_chunk_for_webrtc(root_hash, idx, &buf) else {
            // Staging failed — nothing sent, return the tokens.
            seed_budget.refund(budgeted);
            continue;
        };
        let _ = event_tx.send(NetworkEvent::WebRtcSendFile {
            peer_id: sender_peer_id.to_string(),
            transfer_id,
            file_path: temp_path.to_string_lossy().to_string(),
            total_size: ct_len as u64,
            kind: "share_chunk".to_string(),
            shard_index: 0,
            chunk_index: idx,
        }).await;
        bytes_served += ct_len as u64;
    }
    bytes_served
}

/// Plaintext byte length of chunk `idx` (the final chunk may be short).
fn chunk_plain_len(idx: u32, chunk_count: u32, total_size: u64, chunk_size: u32) -> usize {
    if idx == chunk_count - 1 {
        (total_size - idx as u64 * chunk_size as u64) as usize
    } else {
        chunk_size as usize
    }
}

/// Read `want` plaintext bytes at `offset` and encrypt them as chunk `idx`.
/// Returns None on any seek/read/encrypt failure (caller skips the chunk).
fn read_encrypt_chunk(
    path: &Path,
    key: &[u8; 32],
    idx: u32,
    want: usize,
    offset: u64,
) -> Option<Vec<u8>> {
    let pt_buf = crate::node::at_rest::read_range(path, offset, want).ok()?;
    if pt_buf.len() != want { return None; }
    encrypt_chunk(key, idx, &pt_buf).ok()
}

/// Stage one encrypted chunk to a `.send_*.tmp` file for the WebRTC send
/// pipeline. Returns (transfer_id, temp_path) or None on failure.
fn stage_chunk_for_webrtc(root_hash: &str, idx: u32, buf: &[u8]) -> Option<(String, PathBuf)> {
    let short_root = &root_hash[..32];
    let transfer_id = format!("{short_root}:{idx}");
    let temp_path = match shares_dir() {
        Ok(d) => d.join(format!(".send_{short_root}_{idx}.tmp")),
        Err(_) => return None,
    };
    if std::fs::write(&temp_path, buf).is_err() { return None; }
    Some((transfer_id, temp_path))
}

async fn finalize_completed_download(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: &str,
    file_name: &str,
    save_dir: Option<&PathBuf>,
) {
    let dir = match save_dir {
        Some(d) => d.clone(),
        None => match shares_dir() { Ok(d) => d, Err(_) => return },
    };
    if let Some(s) = registry.get_mut(root_hash) { s.writer = None; }
    let final_p = match land_partial(&dir, root_hash, file_name) {
        Ok(p) => p,
        Err(e) => {
            hollow_log!("[SHARE] rename .partial -> final failed: {e}");
            return;
        }
    };
    let is_hidden = match registry.get(root_hash) {
        Some(s) => s.hidden,
        // Registry entry gone mid-finalize: fall back to the persisted share row,
        // where hidden shares are exactly the channel-context ones (server_id set).
        // If even the row is missing, treat as hidden, so a hidden download is
        // never auto-seeded or un-hidden.
        None => open_message_store(bundle_keypair)
            .and_then(|store| store.load_share(root_hash).ok().flatten())
            .map(|s| s.server_id.is_some())
            .unwrap_or(true),
    };
    persist_share_completion(bundle_keypair, root_hash, &final_p, is_hidden);
    if let Some(s) = registry.get_mut(root_hash) {
        s.data_path = Some(final_p.clone());
        s.seeding = !is_hidden;
    }
    let _ = event_tx.send(NetworkEvent::ShareCompleted {
        root_hash: root_hash.to_string(),
        disk_path: final_p.to_string_lossy().to_string(),
    }).await;
}

/// Moves a finished download's `.partial` in `dir` to its final name. The name is
/// the sender's and a move replaces its target, so a taken one is refused and the
/// download stays a `.partial` (HOL-SEC-256).
fn land_partial(dir: &std::path::Path, root_hash: &str, file_name: &str) -> Result<PathBuf, String> {
    let final_p = unique_final_path(dir, file_name);
    if final_p.exists() {
        return Err("no free file name".to_string());
    }
    crate::node::at_rest::rename(&partial_path_in(dir, root_hash), &final_p)?;
    Ok(final_p)
}

/// Final download path for `file_name` inside `dir`, appending " (1)", " (2)",
/// ... before the extension to avoid collisions with existing files.
///
/// SECURITY: `file_name` is sender-controlled, so it goes through
/// `safe_file_name` before it ever touches the filesystem. With every
/// collision name taken it returns a taken one: a caller that must never
/// replace a file checks.
pub(crate) fn unique_final_path(dir: &std::path::Path, file_name: &str) -> PathBuf {
    let safe_name = safe_file_name(file_name);
    if safe_name != file_name {
        hollow_log!("[HOLLOW-SECURITY] Share file name sanitized ({} chars)", file_name.len());
    }

    let mut final_p = dir.join(&safe_name);
    if final_p.exists() {
        let stem = std::path::Path::new(&safe_name)
            .file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = std::path::Path::new(&safe_name)
            .extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        for i in 1..1000 {
            final_p = if ext.is_empty() {
                dir.join(format!("{stem} ({i})"))
            } else {
                dir.join(format!("{stem} ({i}).{ext}"))
            };
            if !final_p.exists() { break; }
        }
    }

    // Backstop: `safe_file_name` guarantees a single inert component, so this
    // can only fire if that guarantee is ever broken by a future edit. Refuse to
    // hand back a path outside `dir` rather than trusting the invariant.
    if final_p.parent() != Some(dir) {
        hollow_log!(
            "[HOLLOW-SECURITY] Refusing out-of-directory share path {} — using fallback",
            crate::log::redact_file(&final_p)
        );
        return dir.join(FALLBACK_DOWNLOAD_NAME);
    }
    final_p
}

/// Persist download completion to the DB. Hidden shares (channel files) don't
/// auto-seed — the receiver opts in via "Keep & Seed".
fn persist_share_completion(
    bundle_keypair: &NativeKeypair,
    root_hash: &str,
    final_p: &std::path::Path,
    is_hidden: bool,
) {
    if let Some(store) = open_message_store(bundle_keypair) {
        let _ = store.mark_share_complete(root_hash, &final_p.to_string_lossy(), now_unix_secs() as i64);
        if !is_hidden {
            let _ = store.set_share_seeding(root_hash, true);
        }
    }
}

pub async fn handle_envelope_share_chunk_response(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    root_hash: String,
    index: u32,
    data_b64: String,
) {
    hollow_log!("[SHARE] WARN: unexpected relay-routed ShareChunkResponse");
    let ct = match base64::engine::general_purpose::STANDARD.decode(&data_b64) {
        Ok(b) => b,
        Err(e) => { hollow_log!("[SHARE] chunk b64 decode: {e}"); return; }
    };
    let Some(state) = registry.get_mut(&root_hash) else { return; };
    let Some(ref manifest) = state.manifest else { return; };
    if index >= manifest.chunk_count { return; }

    // Verify ciphertext SHA-256 matches the manifest claim.
    let h = Sha256::digest(&ct);
    let expected = manifest.chunk_hashes[index as usize];
    if h.as_slice() != expected.as_slice() {
        hollow_log!("[SHARE] chunk {index} hash mismatch — rejecting");
        return;
    }

    // Decrypt with the link key.
    let pt = match decrypt_chunk(&state.key, index, &ct) {
        Ok(p) => p,
        Err(e) => {
            hollow_log!("[SHARE] chunk {index} decrypt failed: {e}");
            // A persistent decrypt failure means the link key is wrong.
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash, error: "decryption failed".to_string(),
            }).await;
            return;
        }
    };

    // One transport chunk is one at-rest chunk, so an out-of-order download never
    // needs the neighbours it has not fetched.
    if let Some(w) = state.writer.as_mut()
        && w.write_chunk(index, &pt).is_err()
    {
        return;
    }
    state.have.set(index);
    state.bytes_downloaded += pt.len() as u64;
    state.inflight.remove(&index);

    let now_inst = Instant::now();
    state.speed_samples.push((now_inst, pt.len()));
    let window = Duration::from_secs_f64(SPEED_WINDOW_SECS);
    state.speed_samples.retain(|(t, _)| now_inst.duration_since(*t) <= window);
    let window_bytes: usize = state.speed_samples.iter().map(|(_, b)| b).sum();
    let window_dt = state.speed_samples.first()
        .map(|(t, _)| now_inst.duration_since(*t).as_secs_f64())
        .unwrap_or(SPEED_WINDOW_SECS);
    state.speed_bps = if window_dt > 0.01 {
        (window_bytes as f64 / window_dt).round() as u64
    } else {
        0
    };

    let chunks_have = state.have.count_set();
    let chunks_total = state.have.chunk_count;
    let complete = state.have.is_complete();
    let bytes_per_sec = state.speed_bps;
    let (seeders, leechers) = state.seeder_leecher_counts();
    let file_name = state.manifest.as_ref().map(|m| m.file_name.clone()).unwrap_or_default();
    let save_dir = state.save_dir.clone();
    let bitmap_snapshot = state.have.as_bytes().to_vec();

    // Persist the bitmap snapshot (cheap; small blob).
    if let Some(store) = open_message_store(bundle_keypair) {
        let _ = store.save_chunk_bitmap(&root_hash, &bitmap_snapshot, now_unix_secs() as i64);
    }

    let _ = event_tx.send(NetworkEvent::ShareProgress {
        root_hash: root_hash.clone(),
        chunks_have, chunks_total,
        seeders, leechers, bytes_per_sec,
    }).await;

    if complete {
        finalize_completed_download(
            registry, bundle_keypair, event_tx,
            &root_hash, &file_name, save_dir.as_ref(),
        ).await;
    }
}

// ── WebRTC binary chunk completion (called from swarm.rs WebRtcTransferComplete dispatch) ──

/// Receiver-side handler when a chunk arrives via WebRTC binary frames. Mirrors
/// the verify, decrypt, write and progress logic of the envelope path, but reads
/// the ciphertext from the temp file Dart wrote.
///
/// `transfer_id` is the wire id `"{short_root}:{idx}"`, resolved to the full
/// root_hash by matching active shares (128 bits, so collisions are negligible).
pub async fn handle_webrtc_share_chunk_complete(
    registry: &mut ShareRegistry,
    bundle_keypair: &NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    transfer_id: String,
    chunk_index: u32,
    temp_path: String,
) {
    // Resolve short_root → full root_hash via registry lookup.
    let short_root = transfer_id.split(':').next().unwrap_or("");
    let root_hash = match registry.keys().find(|rh| rh.starts_with(short_root)).cloned() {
        Some(rh) => rh,
        None => {
            hollow_log!("[SHARE-WEBRTC] no active share matches short_root {short_root}");
            let _ = tokio::fs::remove_file(&temp_path).await;
            return;
        }
    };

    // Read + delete the staged ciphertext.
    let ct = match tokio::fs::read(&temp_path).await {
        Ok(b) => b,
        Err(e) => {
            hollow_log!("[SHARE-WEBRTC] read temp failed: {e}");
            return;
        }
    };
    let _ = tokio::fs::remove_file(&temp_path).await;

    let Some(state) = registry.get_mut(&root_hash) else { return; };
    let Some(ref manifest) = state.manifest else { return; };
    if chunk_index >= manifest.chunk_count { return; }

    // Verify SHA-256(ciphertext) matches the manifest claim.
    let h = Sha256::digest(&ct);
    let expected = manifest.chunk_hashes[chunk_index as usize];
    if h.as_slice() != expected.as_slice() {
        hollow_log!("[SHARE-WEBRTC] chunk {chunk_index} hash mismatch — rejecting");
        return;
    }

    // Decrypt with the link key.
    let pt = match decrypt_chunk(&state.key, chunk_index, &ct) {
        Ok(p) => p,
        Err(e) => {
            hollow_log!("[SHARE-WEBRTC] chunk {chunk_index} decrypt failed: {e}");
            let _ = event_tx.send(NetworkEvent::ShareFailed {
                root_hash, error: "decryption failed".to_string(),
            }).await;
            return;
        }
    };

    if let Some(w) = state.writer.as_mut()
        && w.write_chunk(chunk_index, &pt).is_err()
    {
        return;
    }
    state.have.set(chunk_index);
    state.bytes_downloaded += pt.len() as u64;
    state.inflight.remove(&chunk_index);

    let now_inst = Instant::now();
    state.speed_samples.push((now_inst, pt.len()));
    let window = Duration::from_secs_f64(SPEED_WINDOW_SECS);
    state.speed_samples.retain(|(t, _)| now_inst.duration_since(*t) <= window);
    let window_bytes: usize = state.speed_samples.iter().map(|(_, b)| b).sum();
    let window_dt = state.speed_samples.first()
        .map(|(t, _)| now_inst.duration_since(*t).as_secs_f64())
        .unwrap_or(SPEED_WINDOW_SECS);
    state.speed_bps = if window_dt > 0.01 {
        (window_bytes as f64 / window_dt).round() as u64
    } else {
        0
    };

    let chunks_have = state.have.count_set();
    let chunks_total = state.have.chunk_count;
    let complete = state.have.is_complete();
    let bytes_per_sec = state.speed_bps;
    let (seeders, leechers) = state.seeder_leecher_counts();
    let file_name = state.manifest.as_ref().map(|m| m.file_name.clone()).unwrap_or_default();
    let save_dir = state.save_dir.clone();
    let bitmap_snapshot = state.have.as_bytes().to_vec();

    if let Some(store) = open_message_store(bundle_keypair) {
        let _ = store.save_chunk_bitmap(&root_hash, &bitmap_snapshot, now_unix_secs() as i64);
    }

    let _ = event_tx.send(NetworkEvent::ShareProgress {
        root_hash: root_hash.clone(),
        chunks_have, chunks_total,
        seeders, leechers, bytes_per_sec,
    }).await;

    if complete {
        finalize_completed_download(
            registry, bundle_keypair, event_tx,
            &root_hash, &file_name, save_dir.as_ref(),
        ).await;
    }
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn seeding_share(manifest: Option<ShareManifest>) -> ShareSwarmState {
        let now = Instant::now();
        let chunks = manifest.as_ref().map_or(0, |m| m.chunk_count);
        let mut have = ChunkBitmap::empty(chunks);
        for i in 0..chunks { have.set(i); }
        ShareSwarmState {
            root_hash: [0; 32], key: [0; 32], manifest, file_ext: String::new(), save_dir: None,
            have, data_path: None, writer: None, seeding: true, bytes_uploaded: 0,
            bytes_downloaded: 0, peer_have: HashMap::new(), inflight: HashMap::new(), dial_after: HashMap::new(),
            last_have_broadcast: now.into(), speed_samples: Vec::new(), speed_bps: 0,
            manifest_requested_at: None, last_seeding_emit: now, sequential: false,
            hidden: false, server_id: None, context_type: None,
        }
    }

    /// H19: anyone in a share's room (and the relay, which sees every manifest)
    /// could replay the manifest to a seeder and zero its have-bitmap, so it stopped
    /// serving; and before a manifest arrived, a Have naming four billion chunks
    /// allocated half a gigabyte per sender.
    #[tokio::test]
    async fn a_share_takes_its_manifest_once_and_haves_only_against_it() {
        let manifest = ShareManifest {
            version: MANIFEST_VERSION, file_name: "a.bin".into(), mime: "application/octet-stream".into(),
            total_size: 3 * CHUNK_SIZE as u64, chunk_size: CHUNK_SIZE, chunk_count: 3,
            chunk_hashes: vec![[1; 32], [2; 32], [3; 32]], created_at: 1, note: None,
        };
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let root = hex::encode(manifest_root_hash(&bytes));
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let (tx, _rx) = mpsc::channel(8);
        let kp = NativeKeypair::from_secret_bytes(&[5; 32]);

        let mut registry = new_registry();
        registry.insert(root.clone(), seeding_share(Some(manifest)));
        handle_envelope_share_manifest_response(&mut registry, &kp, &tx, root.clone(), b64.clone()).await;
        assert_eq!(registry[&root].have.count_set(), 3, "a replayed manifest reset the seeder");

        registry.insert(root.clone(), seeding_share(None));
        let (ws_tx, _ws_rx) = mpsc::unbounded_channel();
        handle_envelope_share_have(&mut registry, &ws_tx, "mallory", root.clone(), String::new(), u32::MAX).await;
        assert!(registry[&root].peer_have.is_empty(), "a Have before the manifest was taken");
        handle_envelope_share_manifest_response(&mut registry, &kp, &tx, root.clone(), b64).await;
        assert!(registry[&root].manifest.is_some(), "the first manifest lands");
    }

    /// C-FILES-06: a publisher's manifest sizes our bitmap and partial file, so one
    /// whose fields do not add up is refused before anything is allocated or emitted.
    #[tokio::test]
    async fn a_share_manifest_that_does_not_add_up_is_refused() {
        let good = ShareManifest {
            version: MANIFEST_VERSION, file_name: "a.bin".into(), mime: "application/octet-stream".into(),
            total_size: 2 * CHUNK_SIZE as u64 + 1, chunk_size: CHUNK_SIZE, chunk_count: 3,
            chunk_hashes: vec![[1; 32], [2; 32], [3; 32]], created_at: 1, note: None,
        };
        assert_eq!(good.well_formed(), Ok(()));
        let huge = MAX_SHARE_CHUNKS + 1;
        let bad: Vec<(&str, ShareManifest)> = vec![
            ("version", ShareManifest { version: MANIFEST_VERSION + 1, ..good.clone() }),
            ("chunk size", ShareManifest { chunk_size: CHUNK_SIZE / 2, ..good.clone() }),
            ("empty", ShareManifest { total_size: 0, chunk_count: 0, chunk_hashes: vec![], ..good.clone() }),
            ("size past its chunks", ShareManifest { total_size: u64::MAX / 2, ..good.clone() }),
            ("chunks past its size", ShareManifest { total_size: CHUNK_SIZE as u64, ..good.clone() }),
            ("ceiling", ShareManifest {
                total_size: huge as u64 * CHUNK_SIZE as u64, chunk_count: huge,
                chunk_hashes: vec![[0; 32]; huge as usize], ..good.clone()
            }),
            ("hash list", ShareManifest { chunk_hashes: vec![[1; 32], [2; 32]], ..good.clone() }),
        ];
        let kp = NativeKeypair::from_secret_bytes(&[5; 32]);
        for (what, manifest) in bad {
            assert!(manifest.well_formed().is_err(), "a manifest with a bad {what} passed");
            if what == "ceiling" {
                continue; // too big for the wire anyway; the rule alone is the point
            }
            let bytes = serde_json::to_vec(&manifest).unwrap();
            let root = hex::encode(manifest_root_hash(&bytes));
            let mut registry = new_registry();
            registry.insert(root.clone(), seeding_share(None));
            let (tx, mut rx) = mpsc::channel(8);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            handle_envelope_share_manifest_response(&mut registry, &kp, &tx, root.clone(), b64).await;
            assert!(registry[&root].manifest.is_none(), "a manifest with a bad {what} was taken");
            assert!(rx.try_recv().is_err(), "a manifest with a bad {what} was announced");
        }
    }

    /// A seed rebuilt at start trusts no stored manifest more than a fresh one.
    #[test]
    fn a_stored_seed_whose_manifest_does_not_add_up_is_skipped() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = MessageStore::open(&tmp.path().join("s.db").to_string_lossy(), &"5e".repeat(32)).unwrap();
        let file = tmp.path().join("seed.bin");
        std::fs::write(&file, b"x").unwrap();
        let manifest = ShareManifest {
            version: MANIFEST_VERSION, file_name: "a.bin".into(), mime: "application/octet-stream".into(),
            total_size: 1, chunk_size: CHUNK_SIZE, chunk_count: 1,
            chunk_hashes: vec![[1; 32]], created_at: 1, note: None,
        };
        let row = |m: &ShareManifest| StoredShare {
            root_hash: hex::encode([3u8; 32]), file_name: "a.bin".into(), file_ext: "bin".into(),
            mime: m.mime.clone(), total_size: m.total_size, chunk_size: m.chunk_size, chunk_count: m.chunk_count,
            manifest_json: serde_json::to_string(m).unwrap(), encryption_key: vec![4; 32], share_link: String::new(),
            state: "completed".into(), seeding: true, disk_path: Some(file.to_string_lossy().into_owned()),
            bytes_uploaded: 0, created_at: 0, completed_at: None, save_dir: None, server_id: None, context_type: None,
        };
        assert!(rebuild_seed_state(row(&manifest), &db).is_some(), "control: a sound seed is rebuilt");
        let bad = ShareManifest { total_size: u64::MAX / 2, ..manifest };
        assert!(rebuild_seed_state(row(&bad), &db).is_none(), "a stored manifest that does not add up was seeded");
    }

    /// A seed rebuilt at start announces its Have at the first tick, on a machine up for
    /// seconds as on one up for days.
    #[test]
    fn a_rebuilt_seed_announces_at_once_on_a_machine_up_for_seconds() {
        let _boot = crate::node::types::booted_moments_ago(Duration::from_secs(2));
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = MessageStore::open(&tmp.path().join("s.db").to_string_lossy(), &"5e".repeat(32)).unwrap();
        let file = tmp.path().join("seed.bin");
        std::fs::write(&file, b"x").unwrap();
        let manifest = ShareManifest {
            version: MANIFEST_VERSION, file_name: "a.bin".into(), mime: "application/octet-stream".into(),
            total_size: 1, chunk_size: CHUNK_SIZE, chunk_count: 1,
            chunk_hashes: vec![[1; 32]], created_at: 1, note: None,
        };
        let row = StoredShare {
            root_hash: hex::encode([3u8; 32]), file_name: "a.bin".into(), file_ext: "bin".into(),
            mime: manifest.mime.clone(), total_size: 1, chunk_size: CHUNK_SIZE, chunk_count: 1,
            manifest_json: serde_json::to_string(&manifest).unwrap(), encryption_key: vec![4; 32], share_link: String::new(),
            state: "completed".into(), seeding: true, disk_path: Some(file.to_string_lossy().into_owned()),
            bytes_uploaded: 0, created_at: 0, completed_at: None, save_dir: None, server_id: None, context_type: None,
        };
        let (_, state) = rebuild_seed_state(row, &db).expect("a sound seed is rebuilt");
        assert!(state.last_have_broadcast.elapsed() >= HAVE_REBROADCAST_INTERVAL, "a rebuilt seed waits out a rebroadcast first");
    }

    fn sent_haves(rx: &mut mpsc::UnboundedReceiver<WsCommand>) -> Vec<(String, String, Vec<u8>)> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                WsCommand::SendDirect { room_code, target_peer, data } => out.push((room_code, target_peer, data)),
                other => panic!("unexpected command {other:?}"),
            }
        }
        out
    }

    /// The early share offer: a peer's first Have is answered with ours, straight to
    /// it, so its Share-lane gate (HOL-SEC-141) holds us before our dial arrives. One
    /// answer per new peer however many Haves it sends; a share without its manifest
    /// takes no Have and so answers none.
    #[tokio::test]
    async fn a_new_link_holder_hears_our_have_once() {
        let manifest = ShareManifest {
            version: MANIFEST_VERSION, file_name: "a.bin".into(), mime: "application/octet-stream".into(),
            total_size: 3 * CHUNK_SIZE as u64, chunk_size: CHUNK_SIZE, chunk_count: 3,
            chunk_hashes: vec![[1; 32], [2; 32], [3; 32]], created_at: 1, note: None,
        };
        let root = hex::encode([7u8; 32]);
        let mut state = seeding_share(Some(manifest));
        state.root_hash = [7; 32];
        state.key = [9; 32];
        let room = state.room_id();
        let mut registry = new_registry();
        registry.insert(root.clone(), state);
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        let none_held = base64::engine::general_purpose::STANDARD.encode([0u8]);

        for _ in 0..50 {
            handle_envelope_share_have(&mut registry, &ws_tx, "p1", root.clone(), none_held.clone(), 3).await;
        }
        let sent = sent_haves(&mut ws_rx);
        assert_eq!(sent.len(), 1, "a flood of Haves from one peer drew {} answers", sent.len());
        let (to_room, to_peer, data) = &sent[0];
        assert_eq!((to_room.as_str(), to_peer.as_str()), (room.as_str(), "p1"), "the answer goes to that peer in the share's room");
        let (r, n, c) = sealed_parts(data);
        match open_control(&registry, &room, &r, &n, &c) {
            Some(HavenMessage::ShareHave { bitmap_b64, chunk_count, .. }) => {
                assert_eq!(chunk_count, 3);
                let bits = base64::engine::general_purpose::STANDARD.decode(bitmap_b64).unwrap();
                assert_eq!(ChunkBitmap::from_bytes(bits, 3).count_set(), 3, "the answer is our own Have");
            }
            _ => panic!("the answer is not our Have sealed under the link key"),
        }

        handle_envelope_share_have(&mut registry, &ws_tx, "p2", root.clone(), none_held.clone(), 3).await;
        assert_eq!(sent_haves(&mut ws_rx).len(), 1, "a second peer hears ours too");
        handle_envelope_share_have(&mut registry, &ws_tx, "p3", root.clone(), none_held.clone(), 4).await;
        assert!(sent_haves(&mut ws_rx).is_empty(), "a Have that does not fit the manifest drew an answer");

        let mut bare = seeding_share(None);
        bare.root_hash = [7; 32];
        registry.insert(root.clone(), bare);
        handle_envelope_share_have(&mut registry, &ws_tx, "p4", root.clone(), none_held, 0).await;
        assert!(sent_haves(&mut ws_rx).is_empty(), "a share without its manifest answered a Have");
        assert!(registry[&root].peer_have.is_empty());
    }

    /// Once a first Have is answered both ends know each other at once, so a complete
    /// copy holds its dial for the peer and the downloader's offer goes first; the
    /// downloader dials at once, and the hold ends on time or when the peer leaves.
    #[tokio::test]
    async fn a_seeder_lets_the_downloader_dial_first() {
        let manifest = ShareManifest {
            version: MANIFEST_VERSION, file_name: "a.bin".into(), mime: "application/octet-stream".into(),
            total_size: 3 * CHUNK_SIZE as u64, chunk_size: CHUNK_SIZE, chunk_count: 3,
            chunk_hashes: vec![[1; 32], [2; 32], [3; 32]], created_at: 1, note: None,
        };
        let root = hex::encode([7u8; 32]);
        let mut seed = seeding_share(Some(manifest.clone()));
        seed.root_hash = [7; 32];
        let mut registry = new_registry();
        registry.insert(root.clone(), seed);
        let (ws_tx, _ws_rx) = mpsc::unbounded_channel();
        let (ev_tx, mut ev_rx) = mpsc::channel(8);
        let none_held = base64::engine::general_purpose::STANDARD.encode([0u8]);
        let dialled = |rx: &mut mpsc::Receiver<NetworkEvent>| {
            let mut out = Vec::new();
            while let Ok(NetworkEvent::ShareNeedWebRtc { peer_id, .. }) = rx.try_recv() { out.push(peer_id); }
            out
        };

        handle_envelope_share_have(&mut registry, &ws_tx, "leech", root.clone(), none_held.clone(), 3).await;
        let now = Instant::now();
        let ends = registry[&root].dial_after["leech"];
        assert!(ends >= now + SEEDER_DIAL_GRACE - Duration::from_secs(1), "the hold is shorter than the grace");
        let none = std::collections::HashSet::new();
        request_missing_webrtc_links(&registry[&root], &none, &ev_tx, now).await;
        request_missing_webrtc_links(&registry[&root], &none, &ev_tx, ends - Duration::from_millis(1)).await;
        assert!(dialled(&mut ev_rx).is_empty(), "the seeder dialled a peer it just met");
        request_missing_webrtc_links(&registry[&root], &none, &ev_tx, ends).await;
        assert_eq!(dialled(&mut ev_rx), vec!["leech".to_string()], "the seeder never dialled after the hold");
        expire_inflight_requests(&mut registry, &root, ends);
        assert!(registry[&root].dial_after.is_empty(), "a spent hold stayed");

        handle_envelope_share_have(&mut registry, &ws_tx, "other", root.clone(), none_held.clone(), 3).await;
        forget_peer(&mut registry, "other");
        assert!(registry[&root].dial_after.is_empty(), "a hold outlived its peer");

        let mut leech = seeding_share(Some(manifest));
        leech.root_hash = [7; 32];
        leech.have = ChunkBitmap::empty(3);
        registry.insert(root.clone(), leech);
        handle_envelope_share_have(&mut registry, &ws_tx, "seed", root.clone(), none_held, 3).await;
        assert!(registry[&root].dial_after.is_empty(), "a downloader held its dial");
        request_missing_webrtc_links(&registry[&root], &none, &ev_tx, Instant::now()).await;
        assert_eq!(dialled(&mut ev_rx), vec!["seed".to_string()], "the downloader did not dial at once");
    }

    fn sealed_parts(bytes: &[u8]) -> (String, String, String) {
        match serde_json::from_slice::<HavenMessage>(bytes).expect("sealed frame parses") {
            HavenMessage::ShareSealed { root_hash, nonce, ct } => (root_hash, nonce, ct),
            other => panic!("expected share_sealed, got {}", other.wire_kind()),
        }
    }

    /// C-24: share control opens only with the link key, only in its own room and
    /// only as control for the share it names.
    #[test]
    fn share_control_opens_only_with_the_link_key() {
        let root = hex::encode([7u8; 32]);
        let mut state = seeding_share(None);
        state.root_hash = [7; 32];
        state.key = [9; 32];
        let room = state.room_id();
        let mut registry = new_registry();
        registry.insert(root.clone(), state);
        let have = HavenMessage::ShareHave { root_hash: root.clone(), bitmap_b64: "AA==".into(), chunk_count: 1 };

        let sealed = seal_control(&[9; 32], &root, &have).expect("seals");
        assert!(!String::from_utf8_lossy(&sealed).contains("bitmap_b64"), "the sealed frame names nothing inside");
        let (r, n, c) = sealed_parts(&sealed);
        assert!(matches!(open_control(&registry, &room, &r, &n, &c), Some(HavenMessage::ShareHave { .. })));

        let (r, n, c) = sealed_parts(&seal_control(&[8; 32], &root, &have).unwrap());
        assert!(open_control(&registry, &room, &r, &n, &c).is_none(), "another key opens nothing");

        let (r, n, c) = sealed_parts(&seal_control(&[9; 32], &root, &have).unwrap());
        assert!(open_control(&registry, "share:elsewhere", &r, &n, &c).is_none(), "only in the share's own room");

        let other_root = hex::encode([6u8; 32]);
        let aimed_elsewhere = HavenMessage::ShareHave { root_hash: other_root, bitmap_b64: "AA==".into(), chunk_count: 1 };
        let (r, n, c) = sealed_parts(&seal_control(&[9; 32], &root, &aimed_elsewhere).unwrap());
        assert!(open_control(&registry, &room, &r, &n, &c).is_none(), "the inner message names this share");
    }

    /// The Share lane's liveness set gates BOTH scheduling and serving. A peer with
    /// only the general hollow-data channel must be invisible to it: that channel
    /// carries TURN, and treating it as a Share transport is what put Share bytes
    /// on the relay (HOLLOW_PLAN 7A).
    #[test]
    fn share_peer_set_is_independent_of_the_general_channel() {
        let mut share_peers: std::collections::HashSet<String> = Default::default();
        handle_share_peer_connected("peer_a".to_string(), &mut share_peers);
        assert!(share_peers.contains("peer_a"));
        assert!(!share_peers.contains("peer_b"), "general-only peer must not appear");

        // A failed Share transfer drops only that peer; the tick re-dials.
        handle_share_transfer_failed(
            "root:7".to_string(), "peer_a".to_string(), "boom".to_string(),
            &mut share_peers,
        );
        assert!(share_peers.is_empty());

        handle_share_peer_connected("peer_a".to_string(), &mut share_peers);
        handle_share_peer_disconnected("peer_a".to_string(), &mut share_peers);
        assert!(share_peers.is_empty());
    }

    /// Share signalling rides its OWN HavenMessage variants, so a client predating
    /// the Share lane DROPS them rather than feeding a Share offer to its
    /// single-connection data-channel layer, where glare would tear down its link.
    #[test]
    fn share_rtc_variants_round_trip_and_are_distinct_from_general() {
        let offer = HavenMessage::RtcShareOffer {
            sdp: "v=0".to_string(),
            conn_id: "abc".to_string(),
        };
        let wire = serde_json::to_string(&offer).unwrap();
        assert!(wire.contains("rtc_share_offer"), "unexpected wire tag: {wire}");
        assert!(matches!(
            serde_json::from_str::<HavenMessage>(&wire).unwrap(),
            HavenMessage::RtcShareOffer { .. }
        ));

        // What an older client does with it: no such variant → refuses to parse.
        #[derive(serde::Deserialize)]
        #[serde(tag = "type")]
        enum LegacyRtcOnly {
            #[serde(rename = "rtc_offer")]
            RtcOffer { sdp: String, conn_id: String },
        }
        assert!(serde_json::from_str::<LegacyRtcOnly>(&wire).is_err());
        let general = serde_json::to_string(&HavenMessage::RtcOffer {
            sdp: "v=0".to_string(),
            conn_id: "abc".to_string(),
        })
        .unwrap();
        assert!(serde_json::from_str::<LegacyRtcOnly>(&general).is_ok());
    }

    /// Every sanitized name must be a single component that stays inside `dir`.
    fn assert_contained(raw: &str) {
        let dir = std::path::Path::new("/base/shares");
        let joined = dir.join(safe_file_name(raw));
        assert_eq!(
            joined.parent(),
            Some(dir),
            "{raw:?} escaped the download directory as {joined:?}"
        );
    }

    #[test]
    fn safe_name_blocks_relative_traversal() {
        // The reported PoC payload, both separator flavours.
        assert_eq!(safe_file_name(r"..\..\..\..\Downloads\poc.txt"), "poc.txt");
        assert_eq!(safe_file_name("../../../../Downloads/poc.txt"), "poc.txt");
        assert_eq!(safe_file_name(".."), FALLBACK_DOWNLOAD_NAME);
        assert_eq!(safe_file_name("."), FALLBACK_DOWNLOAD_NAME);
        for raw in [r"..\..\poc.txt", "../../poc.txt", "..", ".", r"..\", "../"] {
            assert_contained(raw);
        }
    }

    #[test]
    fn safe_name_blocks_absolute_paths() {
        // `Path::join` DISCARDS the base for an absolute argument, so these are
        // arbitrary writes with no `..` involved.
        assert_eq!(
            safe_file_name(r"C:\Users\v\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\x.exe"),
            "x.exe"
        );
        assert_eq!(safe_file_name("/home/u/.bashrc"), ".bashrc");
        assert_eq!(safe_file_name(r"\\evil-host\share\x.dll"), "x.dll");
        for raw in [
            r"C:\Windows\System32\x.dll",
            "/etc/cron.d/x",
            r"\\host\share\x",
            r"C:evil.exe",
        ] {
            assert_contained(raw);
        }
    }

    #[test]
    fn safe_name_blocks_drive_relative_and_ads() {
        // `C:evil` is drive-RELATIVE, still a `join` prefix; `a.txt:evil` is an
        // NTFS alternate data stream.
        assert_eq!(safe_file_name("C:evil.exe"), "C_evil.exe");
        assert_eq!(safe_file_name("a.txt:evil"), "a.txt_evil");
    }

    #[test]
    fn safe_name_strips_windows_trailing_junk() {
        // Windows silently drops trailing dots/spaces at create time.
        assert_eq!(safe_file_name("evil.exe. "), "evil.exe");
        assert_eq!(safe_file_name("  spaced.txt  "), "spaced.txt");
        assert_eq!(safe_file_name("..."), FALLBACK_DOWNLOAD_NAME);
    }

    #[test]
    fn safe_name_escapes_reserved_device_names() {
        // Reserved with ANY extension and on every drive.
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("con.txt"), "_con.txt");
        assert_eq!(safe_file_name("COM1.pdf"), "_COM1.pdf");
        assert_eq!(safe_file_name("LPT9"), "_LPT9");
        // Not reserved — must pass through untouched.
        assert_eq!(safe_file_name("CONTACT.txt"), "CONTACT.txt");
        assert_eq!(safe_file_name("COM10.txt"), "COM10.txt");
    }

    /// HOL-SEC-202: the device-name check judges the name as it is kept, after the cut
    /// to length and the trim behind it, and every name Windows reserves.
    #[test]
    fn a_device_name_is_judged_on_the_name_kept() {
        let cut = format!("CON{}x", " ".repeat(MAX_DOWNLOAD_NAME_BYTES));
        assert_eq!(safe_file_name(&cut), "_CON");
        for raw in ["CON .txt", "aux  .log", "COM0", "lpt0.txt", "COM\u{b9}", "LPT\u{b3}.pdf"] {
            assert!(!is_inert_file_name(raw), "{raw:?} passed as inert");
            assert_eq!(safe_file_name(raw), format!("_{raw}"), "{raw:?} was not escaped");
        }
        assert!(is_inert_file_name(&safe_file_name(&format!("{}{}", "a".repeat(199), "CON"))));
    }

    /// A trim that exposes whitespace trims it too, so a kept name passes the sanitizer
    /// unchanged (the `file_names` fuzz target's stability property).
    #[test]
    fn a_kept_name_ends_and_starts_with_no_whitespace() {
        for (raw, kept) in [("a\u{2000}.", "a"), ("b.\u{200a}", "b"), ("c \u{3000} .", "c"), ("\u{3000}d", "d")] {
            assert_eq!(safe_file_name(raw), kept, "{raw:?}");
            assert!(!is_inert_file_name(raw), "{raw:?} passed as inert");
            assert_eq!(safe_file_name(kept), kept, "{kept:?} is not stable");
        }
    }

    #[test]
    fn safe_name_preserves_legitimate_names() {
        // Regression guard: the sanitizer must NOT be the alphanumeric-only
        // filter used for file IDs — that would reduce these to "pdf"/"png".
        assert_eq!(safe_file_name("Отчёт за июль.pdf"), "Отчёт за июль.pdf");
        assert_eq!(safe_file_name("会议记录.docx"), "会议记录.docx");
        assert_eq!(safe_file_name("vacation 🏖️ (final).png"), "vacation 🏖️ (final).png");
        assert_eq!(safe_file_name("my-file_v2.tar.gz"), "my-file_v2.tar.gz");
    }

    #[test]
    fn safe_name_truncates_on_char_boundary() {
        // 300 Cyrillic chars = 600 bytes; the cap must not split a character.
        let long = "я".repeat(300);
        let out = safe_file_name(&long);
        assert!(out.len() <= MAX_DOWNLOAD_NAME_BYTES);
        assert!(!out.is_empty());
        // Round-trips as valid UTF-8 with no replacement characters.
        assert!(out.chars().all(|c| c == 'я'));
    }

    #[test]
    fn safe_name_strips_bidi_override_spoof() {
        // U+202E makes "evil\u{202E}txt.exe" render as "evil exe.txt".
        assert_eq!(safe_file_name("evil\u{202E}txt.exe"), "evil_txt.exe");
        assert_eq!(safe_file_name("a\u{2066}b\u{2069}c.png"), "a_b_c.png");
        for out in [safe_file_name("x\u{202E}y"), safe_file_name("\u{200F}z")] {
            assert!(!out.chars().any(|c| matches!(c,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}')));
        }
    }

    #[test]
    fn safe_name_never_empty_or_control() {
        for raw in ["", "   ", "\u{0}\u{1}", "/", r"\", "//", r"\\"] {
            let out = safe_file_name(raw);
            assert!(!out.is_empty(), "{raw:?} produced an empty name");
            assert!(!out.contains('/') && !out.contains('\\'));
            assert_contained(raw);
        }
    }

    /// An inert name is exactly one `safe_file_name` keeps: every hostile shape fails it,
    /// and everything the sanitizer makes passes it.
    #[test]
    fn inert_names_are_the_ones_safe_file_name_keeps() {
        for raw in [
            "", ".", "..", "...", "../poc.txt", r"..\poc.txt", "a/b", r"a\b", "/etc/passwd",
            r"C:\x\evil.exe", "C:evil.exe", "a.txt:evil", "evil.exe.", "evil.exe ", "CON",
            "con.txt", "LPT9", "x\u{0}y", "tab\there", "evil\u{202E}txt.exe", "a\u{2066}b",
        ] {
            assert!(!is_inert_file_name(raw), "{raw:?} passed as inert");
            assert!(is_inert_file_name(&safe_file_name(raw)), "{raw:?} sanitized to a name that is not inert");
        }
        for name in ["ab12.png", ".bashrc", "Отчёт за июль.pdf", "vacation 🏖️ (final).png", "CONTACT.txt", "COM10.txt"] {
            assert!(is_inert_file_name(name), "{name:?} is a fine name");
        }
        assert!(is_inert_file_name(&"a".repeat(255)));
        assert!(!is_inert_file_name(&"a".repeat(256)), "a name no filesystem takes");
    }

    #[test]
    fn unique_final_path_stays_inside_dir() {
        let dir = std::env::temp_dir().join("hollow-share-traversal-test");
        std::fs::create_dir_all(&dir).expect("create test dir");
        for raw in [
            r"..\..\..\..\Downloads\poc.txt",
            "../../../../poc.txt",
            r"C:\Windows\System32\evil.dll",
            "/etc/passwd",
        ] {
            let p = unique_final_path(&dir, raw);
            assert_eq!(p.parent(), Some(dir.as_path()), "{raw:?} escaped to {p:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn link_round_trip() {
        let root = [7u8; 32];
        let key = [9u8; 32];
        let link = encode_link(&root, &key);
        assert!(link.starts_with(LINK_SCHEME_PREFIX));
        let info = decode_link(&link).expect("decode");
        assert_eq!(info.root_hash, root);
        assert_eq!(info.key, key);
    }

    #[test]
    fn link_rejects_short_payload() {
        let bad = format!("{LINK_SCHEME_PREFIX}AAAA");
        assert!(decode_link(&bad).is_err());
    }

    #[test]
    fn link_rejects_wrong_scheme() {
        assert!(decode_link("hollow://oops/abcd").is_err());
    }

    #[test]
    fn link_rejects_bad_version() {
        let mut buf = vec![99u8]; // bad version
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&[0u8; 32]);
        let s = format!("{LINK_SCHEME_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf));
        assert!(decode_link(&s).is_err());
    }

    #[test]
    fn chunk_nonce_is_unique_per_index() {
        assert_ne!(chunk_nonce(0), chunk_nonce(1));
        assert_ne!(chunk_nonce(1), chunk_nonce(u32::MAX));
        // First 4 bytes are always zero.
        assert_eq!(&chunk_nonce(42)[..4], &[0u8; 4]);
    }

    #[test]
    fn chunk_encrypt_decrypt_round_trip() {
        let key = [1u8; 32];
        let pt = b"hello hollow share!";
        let ct = encrypt_chunk(&key, 5, pt).unwrap();
        let back = decrypt_chunk(&key, 5, &ct).unwrap();
        assert_eq!(back, pt);
    }

    #[test]
    fn wrong_index_fails_decrypt() {
        let key = [1u8; 32];
        let ct = encrypt_chunk(&key, 5, b"x").unwrap();
        assert!(decrypt_chunk(&key, 6, &ct).is_err());
    }

    #[test]
    fn bitmap_set_and_count() {
        let mut bm = ChunkBitmap::empty(20);
        assert_eq!(bm.count_set(), 0);
        bm.set(0); bm.set(7); bm.set(8); bm.set(19);
        assert!(bm.has(0));
        assert!(bm.has(7));
        assert!(bm.has(8));
        assert!(bm.has(19));
        assert!(!bm.has(1));
        assert_eq!(bm.count_set(), 4);
    }

    #[test]
    fn bitmap_trailing_bits_masked() {
        let bm = ChunkBitmap::from_bytes(vec![0xFF, 0xFF], 10);
        assert_eq!(bm.count_set(), 10);
        assert!(bm.is_complete());
        let bm2 = ChunkBitmap::from_bytes(vec![0xFE, 0xFF], 10);
        assert_eq!(bm2.count_set(), 9);
        assert!(!bm2.is_complete());
    }

    /// C-FILES-03: a chat video too big to send directly is shared from a
    /// cleaned copy, never from the user's file, and one that cannot be
    /// cleaned is refused before any share exists.
    #[test]
    fn a_large_video_send_is_shared_from_a_cleaned_copy() {
        use crate::node::media_strip::fixtures::{mp4_with_location, LOCATION};
        let _g = crate::node::resolver::test_lock();
        let root = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", root.path()) };
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&root.path().join("messages.db").to_string_lossy(), &"5c".repeat(32))
            .expect("init ring");

        let picked = root.path().join("holiday.mp4");
        let original = mp4_with_location();
        std::fs::write(&picked, &original).unwrap();

        let shared = cleaned_send_source(picked.to_str().unwrap()).expect("a valid video is shared");
        let shared = Path::new(&shared);
        assert_ne!(shared, picked.as_path(), "never the user's own file");
        assert!(is_send_copy(shared), "the copy lives in its own folder under shares/");
        assert_eq!(shared.file_name(), picked.file_name(), "the receiver sees the name that was picked");
        assert!(crate::node::at_rest::is_encrypted(shared), "the copy is protected at rest");
        let served = crate::node::at_rest::read_all(shared).unwrap();
        assert_eq!(served.len(), original.len());
        assert!(!served.windows(LOCATION.len()).any(|w| w == LOCATION), "the share serves no location");
        assert_eq!(std::fs::read(&picked).unwrap(), original, "the user's file is untouched");

        let broken = root.path().join("broken.mov");
        std::fs::write(&broken, b"not a movie").unwrap();
        assert_eq!(
            cleaned_send_source(broken.to_str().unwrap()),
            Err(crate::node::media_strip::REFUSED.to_string()),
        );

        let doc = root.path().join("notes.pdf");
        std::fs::write(&doc, b"%PDF").unwrap();
        assert_eq!(cleaned_send_source(doc.to_str().unwrap()).unwrap(), doc.to_str().unwrap(), "a file is shared as it lies");

        crate::node::at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
    }

    /// Dart pairs a large chat send with the share it made by
    /// `pickedPath.endsWith(manifest.file_name)` (file_transfer_provider.dart), and
    /// the manifest names the copy, so a dot-named pick must keep its name.
    #[test]
    fn rev254_a_large_dot_named_send_still_pairs_with_its_share() {
        use crate::node::media_strip::fixtures::mp4_with_location;
        let _g = crate::node::resolver::test_lock();
        let root = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", root.path()) };
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&root.path().join("messages.db").to_string_lossy(), &"6a".repeat(32))
            .expect("init ring");
        let picked = root.path().join(".holiday.mp4");
        std::fs::write(&picked, mp4_with_location()).unwrap();
        let shared = cleaned_send_source(picked.to_str().unwrap()).expect("a valid video is shared");
        let manifest_name = Path::new(&shared).file_name().unwrap().to_string_lossy().to_string();
        crate::node::at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };
        assert_eq!(manifest_name, ".holiday.mp4", "the copy keeps the picked name");
        assert!(
            picked.to_string_lossy().ends_with(&manifest_name),
            "Dart's endsWith match must find the pending send: picked {:?}, manifest name {manifest_name:?}",
            picked.file_name()
        );
    }

    /// A share's name is the sender's and a move replaces its target, so with
    /// every collision name taken the download stays a `.partial` (HOL-SEC-256).
    #[test]
    fn a_finished_share_never_lands_on_a_taken_name() {
        let _g = crate::node::resolver::test_lock();
        let root = crate::test_tmp::tempdir().expect("tempdir");
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", root.path()) };
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&root.path().join("messages.db").to_string_lossy(), &"7c".repeat(32))
            .expect("init ring");
        let dir = root.path().join("shares");
        std::fs::create_dir_all(&dir).unwrap();
        let hash = "ef".repeat(32);

        std::fs::write(partial_path_in(&dir, &hash), b"first").unwrap();
        let free = land_partial(&dir, &hash, "x.mp4");
        std::fs::write(dir.join("x.mp4"), b"taken").unwrap();
        for i in 1..1000 {
            std::fs::write(dir.join(format!("x ({i}).mp4")), b"taken").unwrap();
        }
        std::fs::write(partial_path_in(&dir, &hash), b"second").unwrap();
        let full = land_partial(&dir, &hash, "x.mp4");
        let last = std::fs::read(dir.join("x (999).mp4"));
        let partial_kept = partial_path_in(&dir, &hash).exists();
        crate::node::at_rest::reset_for_test();
        unsafe { std::env::remove_var("HOLLOW_DATA_DIR") };

        assert_eq!(free.ok().and_then(|p| p.file_name().map(|n| n.to_owned())), Some("x.mp4".into()), "a free name lands");
        assert!(full.is_err(), "no free name: nothing lands, got {full:?}");
        assert_eq!(last.as_deref().ok(), Some(&b"taken"[..]), "no taken name is replaced");
        assert!(partial_kept, "the download stays a .partial");
    }
}
