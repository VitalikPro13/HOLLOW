use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::aead::generic_array::typenum::Unsigned;
use aes_gcm::aead::{Aead, AeadCore};
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use serde::{Deserialize, Serialize};

use super::adaptive::{apply_tier_multiplier, compute_adaptive_params, determine_tier, VaultMode};
use super::content_store::content_id;
use super::erasure;
use super::placement::{place, ShardPlacement};

/// Manifest describing a vault-stored file. Contains the AES decryption key.
/// Encrypted with MLS group key before broadcast, stored in SQLCipher at rest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultManifest {
    pub content_id: String,
    pub encryption_key: String, // 32-byte AES key, hex-encoded
    pub nonce: String,          // 12-byte AES-GCM nonce, hex-encoded
    pub original_size: u64,
    pub k: u16,          // 0 = full replication sentinel
    pub m: u16,          // 0 = full replication sentinel
    pub shard_count: u16,
    pub file_name: String,
    pub mime_type: String,
    pub storage_tier: String,
    pub created_at: i64,
    pub creator_peer_id: String,
    pub channel_id: String,
    /// Message ID linking this manifest to the file record in the files table.
    #[serde(default)]
    pub message_id: String,
    /// SHA-256 of each stored erasure shard, by index: a holder tells the creator's shard
    /// from a planted one without a rebuild. Empty under replication.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shard_hashes: Vec<String>,
}

impl VaultManifest {
    /// Why this manifest cannot describe a file Hollow sends, `None` when it can: a file
    /// over the send limit, or a shard geometry no upload makes (erasure names k + m
    /// shards, k at least one, m never above k, no more than the widest geometry the
    /// vault uses). A download pulls k shards a manifest names, so its size bounds what a
    /// tap fetches, and few data shards under many others would make the split of a
    /// rebuilt file many times its size.
    pub fn shape_refused(&self) -> Option<&'static str> {
        if self.original_size > crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE {
            return Some("the file is over the send limit");
        }
        if self.k == 0 && self.m == 0 {
            return None;
        }
        let widest = match compute_adaptive_params(usize::MAX) {
            VaultMode::ErasureCoding { k, m } => k + m,
            VaultMode::FullReplication => 1,
        };
        let n = self.k as usize + self.m as usize;
        let hashes_fit = self.shard_hashes.is_empty() || self.shard_hashes.len() == n;
        (self.k == 0 || self.m > self.k || n > widest || self.shard_count as usize != n || !hashes_fit)
            .then_some("its shard count does not fit an erasure geometry")
    }

    /// The most bytes stored shard `si` of this content may hold: what an upload makes
    /// of a file of `original_size`, the whole ciphertext under replication, else its
    /// packed erasure shard. Its pinned hash proves which bytes, never how many.
    pub fn shard_len_bound(&self, si: u16) -> u64 {
        let sealed = self.original_size.saturating_add(GCM_TAG_LEN);
        if self.k == 0 && self.m == 0 {
            return sealed;
        }
        erasure::packed_shard_len(sealed, self.k as usize, self.m as usize, &self.content_id, si)
    }

    /// The SHA-256 a stored shard `si` must have, when the manifest pins one. A replicated
    /// copy is the whole ciphertext, so its hash is the content id.
    pub fn shard_hash(&self, si: u16) -> Option<&str> {
        if self.k == 0 && self.m == 0 {
            return Some(&self.content_id);
        }
        if self.shard_hashes.len() != self.k as usize + self.m as usize {
            return None;
        }
        self.shard_hashes
            .get(si as usize)
            .map(String::as_str)
            .filter(|hash| super::content_store::is_content_id(hash))
    }
}

/// What `aes_encrypt` adds to a file: the vault's ciphertext is this much longer.
const GCM_TAG_LEN: u64 = <<Aes256Gcm as AeadCore>::TagSize as Unsigned>::U64;

/// AES-256-GCM encrypted output.
pub struct EncryptedFile {
    pub ciphertext: Vec<u8>,
    pub key: [u8; 32],
    pub nonce: [u8; 12],
}

/// The prepared upload plan — everything needed to distribute a file.
pub struct UploadPlan {
    pub manifest: VaultManifest,
    /// Shards indexed by shard_index. For full replication: single entry at index 0.
    pub shards: Vec<(u16, Vec<u8>)>,
    pub placements: Vec<ShardPlacement>,
    pub content_id: String,
}

// ── AES-256-GCM helpers ──────────────────────────────────────

/// Generate a random AES-256-GCM key and nonce without encrypting.
/// Used when only the key/nonce are needed for the FileHeader (vault-only path).
pub fn aes_generate_key_nonce() -> Result<([u8; 32], [u8; 12]), String> {
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| format!("Failed to generate AES key: {e}"))?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|e| format!("Failed to generate AES nonce: {e}"))?;
    Ok((key, nonce))
}

/// Encrypt plaintext with AES-256-GCM using a random key and nonce.
pub fn aes_encrypt(plaintext: &[u8]) -> Result<EncryptedFile, String> {
    let mut key_bytes = [0u8; 32];
    getrandom::fill(&mut key_bytes)
        .map_err(|e| format!("Failed to generate AES key: {e}"))?;
    let mut nonce_bytes = [0u8; 12];
    getrandom::fill(&mut nonce_bytes)
        .map_err(|e| format!("Failed to generate AES nonce: {e}"))?;

    let key = Key::<Aes256Gcm>::from(key_bytes);
    let cipher = Aes256Gcm::new(&key);
    let nonce = Nonce::from(nonce_bytes);

    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| format!("AES-256-GCM encryption failed: {e}"))?;

    Ok(EncryptedFile {
        ciphertext,
        key: key_bytes,
        nonce: nonce_bytes,
    })
}

/// Decrypt AES-256-GCM ciphertext. Used by the download pipeline.
pub fn aes_decrypt(
    ciphertext: &[u8],
    key: &[u8; 32],
    nonce: &[u8; 12],
) -> Result<Vec<u8>, String> {
    let aes_key = Key::<Aes256Gcm>::from(*key);
    let cipher = Aes256Gcm::new(&aes_key);
    let aes_nonce = Nonce::from(*nonce);

    cipher
        .decrypt(&aes_nonce, ciphertext)
        .map_err(|e| format!("AES-256-GCM decryption failed: {e}"))
}

// ── Upload orchestration ─────────────────────────────────────

/// Prepare a complete upload plan: erasure coding, placement and manifest, from
/// pre-encrypted data and a pre-computed content_id. Pure, with no I/O.
#[allow(clippy::too_many_arguments)]
pub fn prepare_upload(
    ciphertext: &[u8],
    cid: &str,
    aes_key: &[u8; 32],
    aes_nonce: &[u8; 12],
    file_name: &str,
    mime_type: &str,
    channel_id: &str,
    original_size: u64,
    our_peer_id: &str,
    members: &[String],
    pledges: &HashMap<String, u64>,
    message_id: &str,
) -> Result<UploadPlan, String> {
    let tier = determine_tier(mime_type);
    let mode = compute_adaptive_params(members.len());

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let (shards, placements, k_val, m_val, shard_count) = match &mode {
        VaultMode::FullReplication => {
            // Single "shard" = full ciphertext, sent to every eligible member
            let shards = vec![(0u16, ciphertext.to_vec())];
            let placements = place(cid, &mode, members, pledges);
            (shards, placements, 0u16, 0u16, 0u16)
        }
        VaultMode::ErasureCoding { k, m } => {
            let (k_adj, m_adj) = apply_tier_multiplier(*k, *m, tier);
            let encoded = erasure::encode(ciphertext, k_adj, m_adj, cid)?;
            let n = encoded.len();
            let shards: Vec<(u16, Vec<u8>)> = encoded
                .into_iter()
                .enumerate()
                .map(|(i, data)| (i as u16, data))
                .collect();
            let ec_mode = VaultMode::ErasureCoding {
                k: k_adj,
                m: m_adj,
            };
            let placements = place(cid, &ec_mode, members, pledges);
            (shards, placements, k_adj as u16, m_adj as u16, n as u16)
        }
    };
    let shard_hashes = if shard_count == 0 {
        Vec::new()
    } else {
        shards.iter().map(|(_, shard)| content_id(shard)).collect()
    };

    let manifest = VaultManifest {
        content_id: cid.to_string(),
        encryption_key: hex::encode(aes_key),
        nonce: hex::encode(aes_nonce),
        original_size,
        k: k_val,
        m: m_val,
        shard_count,
        file_name: file_name.to_string(),
        mime_type: mime_type.to_string(),
        storage_tier: tier.as_str().to_string(),
        created_at: now,
        creator_peer_id: our_peer_id.to_string(),
        channel_id: channel_id.to_string(),
        message_id: message_id.to_string(),
        shard_hashes,
    };

    Ok(UploadPlan {
        manifest,
        shards,
        placements,
        content_id: cid.to_string(),
    })
}

/// Guess MIME type from file extension.
pub fn mime_from_ext(ext: &str) -> String {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Extract file extension from a filename.
pub fn ext_from_filename(name: &str) -> String {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_lowercase()
}

// ── Download / reconstruction ────────────────────────────────

/// Rebuild `manifest`'s content from its shards and decrypt it.
pub fn reconstruct_file(
    manifest: &VaultManifest,
    packed_shards: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, String> {
    let ciphertext = rebuild_ciphertext(manifest, packed_shards)?;
    decrypt_content(manifest, &ciphertext)
}

/// The ciphertext `manifest`'s shards rebuild, `Err` unless it hashes to the content id:
/// shards from any holder (or a member who knows the key) that do not rebuild exactly
/// this file are refused. A failure here is the shards' or the geometry's, never the key's.
pub fn rebuild_ciphertext(
    manifest: &VaultManifest,
    packed_shards: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, String> {
    let ciphertext = if manifest.k == 0 && manifest.m == 0 {
        // Replication mode — the shard IS the ciphertext (no erasure headers)
        packed_shards
            .iter()
            .flatten()
            .next()
            .cloned()
            .ok_or_else(|| "No shard data available for replication mode".to_string())?
    } else {
        // Erasure mode — decode from packed shards
        erasure::decode(packed_shards, manifest.k as usize, manifest.m as usize)?
    };
    if content_id(&ciphertext) != manifest.content_id {
        return Err("reconstructed content does not match its id".to_string());
    }
    Ok(ciphertext)
}

/// Decrypt content `ciphertext` (already matched to its id) with `manifest`'s key.
pub fn decrypt_content(manifest: &VaultManifest, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let key_vec =
        hex::decode(&manifest.encryption_key).map_err(|e| format!("Invalid AES key hex: {e}"))?;
    let nonce_vec =
        hex::decode(&manifest.nonce).map_err(|e| format!("Invalid nonce hex: {e}"))?;
    let key: [u8; 32] = key_vec
        .try_into()
        .map_err(|_| "AES key must be 32 bytes".to_string())?;
    let nonce: [u8; 12] = nonce_vec
        .try_into()
        .map_err(|_| "AES nonce must be 12 bytes".to_string())?;
    aes_decrypt(ciphertext, &key, &nonce)
}

/// The ciphertext of `manifest`'s content, from its `plaintext`. The key and nonce are used
/// a second time, which is safe over the same bytes only: any other plaintext gives nothing.
pub fn encrypt_again(manifest: &VaultManifest, plaintext: &[u8]) -> Result<Vec<u8>, &'static str> {
    let sized = |hex_text: &str| hex::decode(hex_text).map_err(|_| "its record is damaged");
    let key: [u8; 32] = sized(&manifest.encryption_key)?.try_into().map_err(|_| "its record is damaged")?;
    let nonce: [u8; 12] = sized(&manifest.nonce)?.try_into().map_err(|_| "its record is damaged")?;
    let ciphertext = Aes256Gcm::new(&Key::<Aes256Gcm>::from(key))
        .encrypt(&Nonce::from(nonce), plaintext)
        .map_err(|_| "it cannot be encrypted")?;
    if content_id(&ciphertext) != manifest.content_id {
        return Err("our copy is not the file we uploaded");
    }
    Ok(ciphertext)
}

// ── Vault cache ──────────────────────────────────────────────

use std::collections::HashSet;
use std::path::PathBuf;

/// Default vault cache cap: 1 GB.
pub const VAULT_CACHE_CAP: u64 = 1_073_741_824;

/// Get the vault cache directory path.
pub fn vault_cache_dir() -> PathBuf {
    let dir = crate::identity::data_dir()
        .unwrap_or_else(|_| PathBuf::from("hollow"))
        .join("vault_cache");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The downloaded-files directory, the mirror of `vault_cache_dir()` the Storage
/// Manager's files-cache eviction uses.
pub fn files_dir() -> PathBuf {
    let dir = crate::identity::data_dir()
        .unwrap_or_else(|_| PathBuf::from("hollow"))
        .join("files");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Get the cache file path for a content item.
pub fn cache_path(content_id: &str, ext: &str) -> PathBuf {
    // Both come from a peer's manifest and name a file: only the characters a hex
    // id and a plain extension use survive, so neither can leave the cache folder.
    let clean = |s: &str, max: usize| -> String {
        s.chars().filter(|c| c.is_ascii_alphanumeric()).take(max).collect()
    };
    let safe_id = clean(content_id, 64);
    let safe_ext = match clean(ext, 16) {
        e if e.is_empty() => "bin".to_string(),
        e => e,
    };
    vault_cache_dir().join(format!("{safe_id}.{safe_ext}"))
}

/// Check if a file is in the local vault cache. Returns the path if found.
pub fn check_cache(content_id: &str, ext: &str) -> Option<PathBuf> {
    let path = cache_path(content_id, ext);
    if path.exists() {
        Some(path)
    } else {
        None
    }
}

/// Write decrypted file data to the vault cache. Returns the disk path.
pub fn write_to_cache(content_id: &str, ext: &str, data: &[u8]) -> Result<PathBuf, String> {
    let path = cache_path(content_id, ext);
    crate::node::at_rest::write_all(&path, data)?;
    Ok(path)
}

/// Evict oldest files in `dir` until total size is under max_bytes * 0.8.
/// Files in `exempt_paths` are skipped (e.g. currently playing video).
/// Returns `(deleted_absolute_paths, bytes_freed)`. Does nothing if already
/// under limit. Dir-agnostic core shared by the vault cache and the
/// downloaded-files cache (Storage Manager). A transfer's temp neither counts nor goes:
/// what peers ask of us would else push our own files out.
pub fn evict_dir_if_needed(
    dir: &std::path::Path,
    max_bytes: u64,
    exempt_paths: &HashSet<PathBuf>,
) -> Result<(Vec<String>, u64), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("Failed to read dir: {e}"))?;

    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total_size: u64 = 0;

    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() && !crate::node::file_transfer::is_transfer_temp(&entry.file_name().to_string_lossy()) {
                let size = meta.len();
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((entry.path(), size, modified));
                total_size += size;
            }
        }
    }

    if total_size <= max_bytes {
        return Ok((Vec::new(), 0));
    }

    // Sort by modified time — oldest first (evict oldest)
    files.sort_by(|a, b| a.2.cmp(&b.2));

    let target = (max_bytes as f64 * 0.8) as u64;
    let mut freed: u64 = 0;
    let mut deleted: Vec<String> = Vec::new();

    for (path, size, _) in &files {
        if total_size - freed <= target {
            break;
        }
        if exempt_paths.contains(path) {
            continue;
        }
        if crate::node::at_rest::remove(path).is_ok() {
            freed += size;
            deleted.push(path.to_string_lossy().to_string());
        }
    }

    Ok((deleted, freed))
}

/// Evict oldest vault-cache files until total size is under max_bytes * 0.8.
/// Files in `exempt_paths` are skipped (e.g. currently playing video).
/// Returns bytes freed. Does nothing if already under limit. Thin wrapper over
/// `evict_dir_if_needed` for the vault cache directory.
pub fn evict_cache_if_needed(max_bytes: u64, exempt_paths: &HashSet<PathBuf>) -> Result<u64, String> {
    let (_deleted, freed) = evict_dir_if_needed(&vault_cache_dir(), max_bytes, exempt_paths)?;
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── AES-256-GCM ──────────────────────────────────────────

    /// HOL-SEC-270: the manifest shapes a download may pull.
    #[test]
    fn a_manifest_shape_is_judged_against_the_send_limit_and_its_geometry() {
        let limit = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE;
        let shaped = |size: u64, k: u16, m: u16, count: u16, hashes: usize| VaultManifest {
            content_id: "c".repeat(64),
            encryption_key: "00".repeat(32),
            nonce: "00".repeat(12),
            original_size: size,
            k,
            m,
            shard_count: count,
            file_name: "f.bin".into(),
            mime_type: "application/octet-stream".into(),
            storage_tier: "standard".into(),
            created_at: 1,
            creator_peer_id: "p".into(),
            channel_id: "ch".into(),
            message_id: String::new(),
            shard_hashes: vec!["a".repeat(64); hashes],
        };
        for (m, fits) in [
            (shaped(limit, 0, 0, 0, 0), true),
            (shaped(10, 0, 0, 1, 0), true),
            (shaped(limit, 20, 10, 30, 30), true),
            (shaped(limit, 3, 2, 5, 0), true),
            (shaped(limit + 1, 0, 0, 0, 0), false),
            (shaped(limit + 1, 3, 2, 5, 5), false),
            (shaped(10, 3, 2, 4, 0), false),
            (shaped(10, 0, 2, 2, 0), false),
            (shaped(10, 21, 10, 31, 0), false),
            (shaped(10, 3, 2, 5, 4), false),
            (shaped(10, 1, 29, 30, 30), false),
            (shaped(10, 2, 3, 5, 5), false),
            (shaped(10, 15, 15, 30, 30), true),
        ] {
            assert_eq!(m.shape_refused().is_none(), fits, "size {} k {} m {} count {} hashes {}", m.original_size, m.k, m.m, m.shard_count, m.shard_hashes.len());
        }
        for members in 1..=1200 {
            if let VaultMode::ErasureCoding { k, m } = compute_adaptive_params(members) {
                let made = shaped(limit, k as u16, m as u16, (k + m) as u16, k + m);
                assert_eq!(made.shape_refused(), None, "the split an upload makes for {members} members");
            }
        }
    }

    /// HOL-SEC-270: every shard an upload makes is exactly as long as its manifest
    /// allows, under replication, at k = 3 and at the widest geometry.
    #[test]
    fn a_manifest_bounds_each_shard_at_the_length_its_upload_made() {
        let names = make_members(&["a", "b", "c", "d", "e", "f"]);
        let pledges = make_pledges(&["a", "b", "c", "d", "e", "f"], 1 << 30);
        for size in [1usize, 16, 70_001] {
            let plaintext: Vec<u8> = (0..size).map(|i| (i * 7) as u8).collect();
            let sealed = aes_encrypt(&plaintext).unwrap();
            let cid = content_id(&sealed.ciphertext);
            for members in [3usize, 6] {
                let plan = prepare_upload(
                    &sealed.ciphertext, &cid, &sealed.key, &sealed.nonce, "f.bin", "application/octet-stream",
                    "ch", size as u64, "a", &names[..members], &pledges, "",
                )
                .unwrap();
                assert_eq!(plan.manifest.k == 0, members == 3);
                for (si, shard) in &plan.shards {
                    assert_eq!(shard.len() as u64, plan.manifest.shard_len_bound(*si), "shard {si} of {size} bytes, {members} members");
                }
            }
            let VaultMode::ErasureCoding { k, m } = compute_adaptive_params(usize::MAX) else { unreachable!("the widest geometry is erasure") };
            let widest = VaultManifest {
                content_id: cid.clone(),
                encryption_key: String::new(),
                nonce: String::new(),
                original_size: size as u64,
                k: k as u16,
                m: m as u16,
                shard_count: (k + m) as u16,
                file_name: "f.bin".into(),
                mime_type: "application/octet-stream".into(),
                storage_tier: "standard".into(),
                created_at: 0,
                creator_peer_id: "a".into(),
                channel_id: "ch".into(),
                message_id: String::new(),
                shard_hashes: Vec::new(),
            };
            for (si, shard) in erasure::encode(&sealed.ciphertext, k, m, &cid).unwrap().iter().enumerate() {
                assert_eq!(shard.len() as u64, widest.shard_len_bound(si as u16), "shard {si} of {size} bytes at k={k}");
            }
        }
    }

    #[test]
    fn aes_encrypt_decrypt_round_trip() {
        let data = b"Hello, Haven Vault! This is a secret file.";
        let encrypted = aes_encrypt(data).unwrap();
        assert_ne!(encrypted.ciphertext, data);
        let decrypted = aes_decrypt(&encrypted.ciphertext, &encrypted.key, &encrypted.nonce).unwrap();
        assert_eq!(decrypted, data);
    }

    #[test]
    fn aes_different_keys() {
        let data = b"Same data, different encryptions";
        let e1 = aes_encrypt(data).unwrap();
        let e2 = aes_encrypt(data).unwrap();
        // Random keys → different ciphertexts
        assert_ne!(e1.ciphertext, e2.ciphertext);
        assert_ne!(e1.key, e2.key);
    }

    #[test]
    fn aes_wrong_key_fails() {
        let data = b"test data";
        let encrypted = aes_encrypt(data).unwrap();
        let wrong_key = [0xFFu8; 32];
        let result = aes_decrypt(&encrypted.ciphertext, &wrong_key, &encrypted.nonce);
        assert!(result.is_err());
    }

    #[test]
    fn aes_wrong_nonce_fails() {
        let data = b"test data";
        let encrypted = aes_encrypt(data).unwrap();
        let wrong_nonce = [0xFFu8; 12];
        let result = aes_decrypt(&encrypted.ciphertext, &encrypted.key, &wrong_nonce);
        assert!(result.is_err());
    }

    #[test]
    fn aes_corrupt_ciphertext_fails() {
        let data = b"test data";
        let encrypted = aes_encrypt(data).unwrap();
        let mut corrupted = encrypted.ciphertext.clone();
        if let Some(byte) = corrupted.last_mut() {
            *byte ^= 0xFF;
        }
        let result = aes_decrypt(&corrupted, &encrypted.key, &encrypted.nonce);
        assert!(result.is_err());
    }

    #[test]
    fn aes_empty_data() {
        let encrypted = aes_encrypt(b"").unwrap();
        let decrypted = aes_decrypt(&encrypted.ciphertext, &encrypted.key, &encrypted.nonce).unwrap();
        assert!(decrypted.is_empty());
    }

    #[test]
    fn aes_large_data() {
        let data: Vec<u8> = (0..1_000_000).map(|i| (i % 256) as u8).collect();
        let encrypted = aes_encrypt(&data).unwrap();
        let decrypted = aes_decrypt(&encrypted.ciphertext, &encrypted.key, &encrypted.nonce).unwrap();
        assert_eq!(decrypted, data);
    }

    // ── prepare_upload ───────────────────────────────────────

    fn make_members(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn make_pledges(names: &[&str], amount: u64) -> HashMap<String, u64> {
        names.iter().map(|s| (s.to_string(), amount)).collect()
    }

    #[test]
    fn prepare_upload_full_replication() {
        let data = b"small file for 3-member server";
        let encrypted = aes_encrypt(data).unwrap();
        let cid = content_id(&encrypted.ciphertext);
        let members = make_members(&["peer_a", "peer_b", "peer_c"]);
        let pledges = make_pledges(&["peer_a", "peer_b", "peer_c"], 1_000_000_000);

        let plan = prepare_upload(
            &encrypted.ciphertext, &cid, &encrypted.key, &encrypted.nonce,
            "test.txt", "text/plain", "ch1", data.len() as u64,
            "peer_a", &members, &pledges, "test_msg",
        ).unwrap();

        // Full replication sentinels
        assert_eq!(plan.manifest.k, 0);
        assert_eq!(plan.manifest.m, 0);
        assert_eq!(plan.manifest.shard_count, 0);
        assert_eq!(plan.shards.len(), 1);
        assert_eq!(plan.shards[0].0, 0); // shard_index = 0
        // Placements for all 3 members
        assert_eq!(plan.placements.len(), 3);
    }

    #[test]
    fn prepare_upload_erasure_coding() {
        let data = b"file for 8-member server with erasure coding";
        let encrypted = aes_encrypt(data).unwrap();
        let cid = content_id(&encrypted.ciphertext);
        let members: Vec<String> = (0..8).map(|i| format!("peer_{i}")).collect();
        let pledges: HashMap<String, u64> = members.iter().map(|m| (m.clone(), 1_000_000_000)).collect();

        let plan = prepare_upload(
            &encrypted.ciphertext, &cid, &encrypted.key, &encrypted.nonce,
            "photo.webp", "image/webp", "ch1", data.len() as u64,
            "peer_0", &members, &pledges, "test_msg",
        ).unwrap();

        // 8 members → k=3, m=2 (standard tier, no adjustment)
        assert_eq!(plan.manifest.k, 3);
        assert_eq!(plan.manifest.m, 2);
        assert_eq!(plan.manifest.shard_count, 5);
        assert_eq!(plan.shards.len(), 5);
        assert_eq!(plan.placements.len(), 5);
    }

    /// HOL-SEC-117: the manifest pins every shard it places, so a holder refuses a planted
    /// copy before any rebuild; an older manifest without the list pins no erasure shard.
    #[test]
    fn a_manifest_pins_every_shard_it_places() {
        let encrypted = aes_encrypt(b"file for an 8-member server").unwrap();
        let cid = content_id(&encrypted.ciphertext);
        let upload = |members: &[String]| {
            let pledges: HashMap<String, u64> = members.iter().map(|m| (m.clone(), 1_000_000_000)).collect();
            prepare_upload(
                &encrypted.ciphertext, &cid, &encrypted.key, &encrypted.nonce,
                "a.bin", "application/octet-stream", "ch1", 27, "peer_0", members, &pledges, "m",
            )
            .unwrap()
        };
        let plan = upload(&(0..8).map(|i| format!("peer_{i}")).collect::<Vec<_>>());
        for (si, shard) in &plan.shards {
            assert_eq!(plan.manifest.shard_hash(*si), Some(content_id(shard).as_str()), "HOL-SEC-117: shard {si} is not pinned");
        }
        assert_eq!(plan.manifest.shard_hash(plan.shards.len() as u16), None);

        let replicated = upload(&make_members(&["peer_0", "peer_1", "peer_2"]));
        assert!(replicated.manifest.shard_hashes.is_empty());
        assert_eq!(replicated.manifest.shard_hash(0), Some(cid.as_str()), "a replicated copy is the ciphertext");

        let mut older = serde_json::to_value(&plan.manifest).unwrap();
        older.as_object_mut().unwrap().remove("shard_hashes");
        let older: VaultManifest = serde_json::from_value(older).unwrap();
        assert_eq!(older.shard_hash(0), None, "an older manifest pins no erasure shard");
    }

    #[test]
    fn prepare_upload_audio_standard_tier() {
        let data = b"audio file";
        let encrypted = aes_encrypt(data).unwrap();
        let cid = content_id(&encrypted.ciphertext);
        let members: Vec<String> = (0..8).map(|i| format!("peer_{i}")).collect();
        let pledges: HashMap<String, u64> = members.iter().map(|m| (m.clone(), 1_000_000_000)).collect();

        let plan = prepare_upload(
            &encrypted.ciphertext, &cid, &encrypted.key, &encrypted.nonce,
            "voice.mp3", "audio/mpeg", "ch1", data.len() as u64,
            "peer_0", &members, &pledges, "test_msg",
        ).unwrap();

        assert_eq!(plan.manifest.storage_tier, "standard");
        assert_eq!(plan.manifest.k, 3);
        assert_eq!(plan.manifest.m, 2);
    }

    #[test]
    fn prepare_upload_zero_pledge_excluded() {
        let data = b"file data";
        let encrypted = aes_encrypt(data).unwrap();
        let cid = content_id(&encrypted.ciphertext);
        let members = make_members(&["peer_a", "peer_b", "peer_c"]);
        let mut pledges = make_pledges(&["peer_a", "peer_c"], 1_000_000_000);
        pledges.insert("peer_b".to_string(), 0);

        let plan = prepare_upload(
            &encrypted.ciphertext, &cid, &encrypted.key, &encrypted.nonce,
            "test.txt", "text/plain", "ch1", data.len() as u64,
            "peer_a", &members, &pledges, "test_msg",
        ).unwrap();

        // peer_b excluded from placements (full replication, <6 members)
        for p in &plan.placements {
            assert_ne!(p.target_peer, "peer_b");
        }
    }

    #[test]
    fn manifest_serde_round_trip() {
        let manifest = VaultManifest {
            content_id: "abc123".into(),
            encryption_key: hex::encode([0xAA; 32]),
            nonce: hex::encode([0xBB; 12]),
            original_size: 12345,
            k: 3,
            m: 2,
            shard_count: 5,
            file_name: "photo.webp".into(),
            mime_type: "image/webp".into(),
            storage_tier: "standard".into(),
            created_at: 1710000000,
            creator_peer_id: "12D3KooW...".into(),
            channel_id: "ch1".into(),
            message_id: "msg123".into(),
            shard_hashes: Vec::new(),
        };
        let json = serde_json::to_string(&manifest).unwrap();
        let back: VaultManifest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.content_id, manifest.content_id);
        assert_eq!(back.encryption_key, manifest.encryption_key);
        assert_eq!(back.nonce, manifest.nonce);
        assert_eq!(back.k, manifest.k);
        assert_eq!(back.m, manifest.m);
        assert_eq!(back.original_size, manifest.original_size);
    }

    #[test]
    fn mime_from_ext_common() {
        assert_eq!(mime_from_ext("png"), "image/png");
        assert_eq!(mime_from_ext("mp3"), "audio/mpeg");
        assert_eq!(mime_from_ext("pdf"), "application/pdf");
        assert_eq!(mime_from_ext("xyz"), "application/octet-stream");
    }

    // ── reconstruct_file ─────────────────────────────────────

    #[test]
    fn reconstruct_file_replication() {
        let original = b"Hello, this is a replicated file!";
        let encrypted = aes_encrypt(original).unwrap();
        let cid = content_id(&encrypted.ciphertext);

        let manifest = VaultManifest {
            content_id: cid,
            encryption_key: hex::encode(encrypted.key),
            nonce: hex::encode(encrypted.nonce),
            original_size: original.len() as u64,
            k: 0, m: 0, shard_count: 0,
            file_name: "test.txt".into(),
            mime_type: "text/plain".into(),
            storage_tier: "standard".into(),
            created_at: 0,
            creator_peer_id: "peer".into(),
            channel_id: "ch".into(),
            message_id: String::new(),
            shard_hashes: Vec::new(),
        };

        // Replication: single shard = full ciphertext
        let shards: Vec<Option<Vec<u8>>> = vec![Some(encrypted.ciphertext)];
        let result = reconstruct_file(&manifest, &shards).unwrap();
        assert_eq!(result, original);
    }

    #[test]
    fn reconstruct_file_erasure() {
        let original = b"File to be erasure-coded and reconstructed";
        let encrypted = aes_encrypt(original).unwrap();
        let cid = content_id(&encrypted.ciphertext);

        let k = 3usize;
        let m = 2usize;
        let encoded = erasure::encode(&encrypted.ciphertext, k, m, &cid).unwrap();

        let manifest = VaultManifest {
            content_id: cid,
            encryption_key: hex::encode(encrypted.key),
            nonce: hex::encode(encrypted.nonce),
            original_size: original.len() as u64,
            k: k as u16, m: m as u16, shard_count: (k + m) as u16,
            file_name: "test.dat".into(),
            mime_type: "application/octet-stream".into(),
            storage_tier: "standard".into(),
            created_at: 0,
            creator_peer_id: "peer".into(),
            channel_id: "ch".into(),
            message_id: String::new(),
            shard_hashes: Vec::new(),
        };

        // Drop m parity shards
        let mut shards: Vec<Option<Vec<u8>>> = encoded.into_iter().map(Some).collect();
        for i in k..k + m {
            shards[i] = None;
        }

        let result = reconstruct_file(&manifest, &shards).unwrap();
        assert_eq!(result, original);
    }

    #[test]
    fn reconstruct_file_wrong_key_fails() {
        let original = b"secret data";
        let encrypted = aes_encrypt(original).unwrap();
        let cid = content_id(&encrypted.ciphertext);

        let manifest = VaultManifest {
            content_id: cid,
            encryption_key: hex::encode([0xFFu8; 32]), // wrong key
            nonce: hex::encode(encrypted.nonce),
            original_size: original.len() as u64,
            k: 0, m: 0, shard_count: 0,
            file_name: "test.txt".into(),
            mime_type: "text/plain".into(),
            storage_tier: "standard".into(),
            created_at: 0,
            creator_peer_id: "peer".into(),
            channel_id: "ch".into(),
            message_id: String::new(),
            shard_hashes: Vec::new(),
        };

        let shards: Vec<Option<Vec<u8>>> = vec![Some(encrypted.ciphertext)];
        let result = reconstruct_file(&manifest, &shards);
        assert!(result.is_err());
    }

    /// H10, H11, H14: every member holds a vault file's key, so one could encrypt its
    /// own bytes under it and hand them out as shards. The rebuilt ciphertext must
    /// hash to the content id, which only the real file does.
    #[test]
    fn a_key_holder_cannot_rebuild_other_content() {
        let encrypted = aes_encrypt(b"the real file").unwrap();
        let manifest = VaultManifest {
            content_id: content_id(&encrypted.ciphertext),
            encryption_key: hex::encode(encrypted.key),
            nonce: hex::encode(encrypted.nonce),
            original_size: 13,
            k: 0, m: 0, shard_count: 0,
            file_name: "real.txt".into(),
            mime_type: "text/plain".into(),
            storage_tier: "standard".into(),
            created_at: 0,
            creator_peer_id: "peer".into(),
            channel_id: "ch".into(),
            message_id: String::new(),
            shard_hashes: Vec::new(),
        };
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(encrypted.key));
        let forged = cipher.encrypt(&Nonce::from(encrypted.nonce), &b"someone else's"[..]).unwrap();
        assert!(reconstruct_file(&manifest, &[Some(forged)]).is_err());
        assert_eq!(reconstruct_file(&manifest, &[Some(encrypted.ciphertext)]).unwrap(), b"the real file");
    }

    /// Both parts of a cache file name come from a peer's manifest.
    #[test]
    fn cache_path_stays_inside_the_cache() {
        let path = cache_path("..\\..\\..\\Startup\\evil", "exe:stream");
        assert_eq!(path.parent(), Some(vault_cache_dir().as_path()));
        assert_eq!(path.file_name().unwrap().to_string_lossy(), "Startupevil.exestream");
    }

    // ── cache helpers ────────────────────────────────────────

    #[test]
    fn cache_write_and_check() {
        // The cache writes through the at-rest layer, whose process-global key
        // ring needs a store; a temp ring keeps this off the real identity.
        let _g = crate::node::resolver::test_lock();
        let dir = crate::test_tmp::tempdir().expect("tempdir");
        let db = dir.path().join("messages.db").to_string_lossy().to_string();
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&db, &"6b".repeat(32)).expect("init ring");

        let data = b"cached file data";
        let cid = content_id(data);
        let path = write_to_cache(&cid, "txt", data).unwrap();
        assert!(path.exists());

        let found = check_cache(&cid, "txt");
        assert!(found.is_some());
        assert_eq!(found.unwrap(), path);

        let _ = crate::node::at_rest::remove(&path);
    }

    #[test]
    fn cache_check_nonexistent() {
        assert!(check_cache("nonexistent_content_id_12345", "bin").is_none());
    }

    // ── Generalized LRU evictor (Storage Manager) ────────────────────────

    #[test]
    fn evict_dir_removes_oldest_first_to_target() {
        let dir = crate::test_tmp::tempdir().unwrap();
        // Three 1000-byte files, written oldest→newest with distinct mtimes.
        for name in ["old", "mid", "new"] {
            std::fs::write(dir.path().join(name), vec![0u8; 1000]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // Cap = 1500 bytes (total 3000). Evicts down to target = 1500*0.8 = 1200,
        // i.e. removes the two oldest (3000→1000), leaving "new".
        let (deleted, freed) =
            evict_dir_if_needed(dir.path(), 1500, &HashSet::new()).unwrap();
        assert_eq!(freed, 2000, "freed the two oldest 1000-byte files");
        assert_eq!(deleted.len(), 2);
        assert!(!dir.path().join("old").exists());
        assert!(!dir.path().join("mid").exists());
        assert!(dir.path().join("new").exists(), "newest file is kept");
    }

    /// A transfer's temps are not files we keep: they push nothing out and never go themselves.
    #[test]
    fn evict_dir_passes_transfer_temps_by() {
        let dir = crate::test_tmp::tempdir().unwrap();
        let ours = dir.path().join("a-photo.webp");
        std::fs::write(&ours, vec![0u8; 1000]).unwrap();
        let temps = [".stream_shard_ab.tmp", ".stream_send_cd.tmp", ".ws_recv_ef.0.tmp"].map(|name| dir.path().join(name));
        for temp in &temps {
            std::fs::write(temp, vec![0u8; 1000]).unwrap();
        }
        assert_eq!(evict_dir_if_needed(dir.path(), 1500, &HashSet::new()).unwrap(), (Vec::new(), 0), "transfers in flight cost us our own file");
        assert_eq!(evict_dir_if_needed(dir.path(), 500, &HashSet::new()).unwrap().1, 1000);
        assert!(!ours.exists() && temps.iter().all(|temp| temp.exists()), "a transfer lost its temp");
    }

    #[test]
    fn evict_dir_noop_when_under_cap() {
        let dir = crate::test_tmp::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), vec![0u8; 100]).unwrap();
        let (deleted, freed) =
            evict_dir_if_needed(dir.path(), 10_000, &HashSet::new()).unwrap();
        assert_eq!(freed, 0);
        assert!(deleted.is_empty());
        assert!(dir.path().join("a").exists());
    }

    #[test]
    fn evict_dir_skips_exempt_paths() {
        let dir = crate::test_tmp::tempdir().unwrap();
        // Oldest file is exempt — it must never be deleted even though it's the
        // first eviction candidate; the evictor moves on to the next-oldest.
        let exempt_path = dir.path().join("old_exempt");
        std::fs::write(&exempt_path, vec![0u8; 1000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.path().join("mid"), vec![0u8; 1000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.path().join("new"), vec![0u8; 1000]).unwrap();

        let mut exempt = HashSet::new();
        exempt.insert(exempt_path.clone());

        // Cap 1500 → target 1200. Total 3000; the exempt 1000 can't be touched,
        // so it evicts both non-exempt files (2000) to get under target.
        let (deleted, freed) =
            evict_dir_if_needed(dir.path(), 1500, &exempt).unwrap();
        assert_eq!(freed, 2000, "evicts both non-exempt files");
        assert_eq!(deleted.len(), 2);
        assert!(exempt_path.exists(), "exempt file is never deleted");
        assert!(!dir.path().join("mid").exists());
        assert!(!dir.path().join("new").exists());
    }

    /// A manifest names any size: the bound of its shards is computed, never wrapped.
    #[test]
    fn a_manifest_of_a_huge_file_bounds_its_shards() {
        let manifest = VaultManifest {
            content_id: "c".repeat(64),
            encryption_key: String::new(),
            nonce: String::new(),
            original_size: u64::MAX,
            k: 1,
            m: 1,
            shard_count: 2,
            file_name: "a.bin".into(),
            mime_type: "application/octet-stream".into(),
            storage_tier: "standard".into(),
            created_at: 0,
            creator_peer_id: "peer".into(),
            channel_id: "ch".into(),
            message_id: String::new(),
            shard_hashes: Vec::new(),
        };
        assert_eq!(manifest.shard_len_bound(0), u64::MAX);
    }
}
