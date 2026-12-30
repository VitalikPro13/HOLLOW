# Vault System — Distributed Encrypted Storage

The vault is Hollow's distributed file storage layer. Files uploaded to servers are AES-256-GCM encrypted, optionally erasure-coded into shards, and distributed across server members. Each member stores only their assigned shards on disk in `~/.hollow/vault/{server_id}/`. The system adapts between full replication (small servers) and Reed-Solomon erasure coding (6+ members), with deterministic XOR-distance shard placement, automatic rebalancing on membership changes, and a recovery pool protocol for dead servers.

**Module layout:** `rust/hollow_core/src/vault/` contains the pure-logic crate modules (adaptive, content_store, erasure, pipeline, placement, rebalancer). `rust/hollow_core/src/node/vault_ops.rs` contains the command handlers that wire these modules into the swarm event loop. `rust/hollow_core/src/node/recovery_pool.rs` manages cooperative shard recovery.

---

## adaptive.rs — Vault Mode Selection and Retention

File: `rust/hollow_core/src/vault/adaptive.rs`

### VaultMode Enum

Two modes, selected automatically by member count:

- `VaultMode::FullReplication` — every eligible member stores every file. Used when member_count < 6.
- `VaultMode::ErasureCoding { k, m }` — Reed-Solomon with k data shards and m parity shards. Used when member_count >= 6.

### adaptive:compute_adaptive_params()

Lookup table mapping member_count to VaultMode. k scales logarithmically with member count, m = roughly ceil(k/2). Total shards n = k + m never exceeds 30. Storage overhead converges to ~1.5x.

| Members | Mode | k | m | n = k+m |
|---------|------|---|---|---------|
| 0-5     | FullReplication | - | - | - |
| 6-8     | ErasureCoding | 3 | 2 | 5 |
| 9-15    | ErasureCoding | 5 | 3 | 8 |
| 16-30   | ErasureCoding | 8 | 4 | 12 |
| 31-60   | ErasureCoding | 10 | 5 | 15 |
| 61-150  | ErasureCoding | 12 | 6 | 18 |
| 151-500 | ErasureCoding | 16 | 8 | 24 |
| 501+    | ErasureCoding | 20 | 10 | 30 |

### adaptive:apply_tier_multiplier()

Accepts (k, m, StorageTier), returns (k, m). Currently a no-op identity function for all tiers. `StorageTier::Low` exists for backward compatibility with existing DB rows but behaves identically to Standard. k is never modified.

### adaptive:determine_tier()

Accepts a MIME type string, always returns `StorageTier::Standard`. Low tier is no longer produced but kept in the enum for DB backward compat.

### Retention Policy Helpers

- `adaptive:parse_retention_days(policy)` — parses "365d", "90d", "permanent", etc. into `Option<u32>`. Returns None for "permanent" or empty string.
- `adaptive:retention_for_tier(tier, settings)` — reads `retention_files` from server settings HashMap. Default "365d". The tier parameter is accepted but ignored (Low = Standard).

---

## erasure.rs — Reed-Solomon Erasure Coding

File: `rust/hollow_core/src/vault/erasure.rs`

Uses `reed_solomon_erasure::galois_8::ReedSolomon` for GF(2^8) operations.

### ShardMetadata Struct

Self-describing header prepended to every stored shard. Allows any shard to be independently identified without external metadata:

- `shard_index: u16` — position in the erasure set (0..k+m)
- `content_id: String` — SHA-256 hex of the original encrypted data
- `k: u16` — number of data shards
- `m: u16` — number of parity shards
- `shard_size: u32` — size of each shard in bytes (after padding)
- `total_data_size: u64` — original data size before padding, used to strip padding on decode

### Packing Format

Each stored shard is: `[header_len: u32 LE][header JSON bytes][raw shard data]`

- `erasure:pack_shard(metadata, shard_data)` — serializes ShardMetadata to JSON, prepends 4-byte LE length prefix, appends raw shard bytes.
- `erasure:unpack_shard(packed)` — inverse operation. Validates minimum length (4 bytes for header), reads header_len, deserializes JSON, returns (ShardMetadata, raw_data).

### Raw Encode/Decode (No Headers)

- `erasure:encode_raw(data, k, m)` — splits data into k equal-sized shards (zero-pads last shard if not evenly divisible), creates m empty parity shards, runs `ReedSolomon::encode()`. Returns k+m raw Vec<u8> shards. Validates k >= 1, m >= 1, data non-empty.
- `erasure:decode_raw(shards, k, m, total_data_size)` — takes k+m Option<Vec<u8>> entries (Some = present, None = missing). Requires at least k present. Calls `ReedSolomon::reconstruct_data()`, concatenates data shards, truncates to `total_data_size` to strip padding.

### Packed Encode/Decode (With Headers)

- `erasure:encode(data, k, m, content_id)` — calls `encode_raw()`, then wraps each raw shard with a ShardMetadata header via `pack_shard()`. Returns k+m packed shard byte vectors.
- `erasure:decode(packed_shards, k, m)` — takes k+m Option<Vec<u8>> packed shards. Unpacks each present shard via `unpack_shard()`, validates metadata consistency (all shards must agree on k, m, shard_size, total_data_size), routes shards to correct positions by shard_index, then calls `decode_raw()`. Handles shuffled shard order correctly since each shard self-identifies.

### Performance

Benchmark test (1MB data, k=10, m=5, 50 iterations) targets >100 MB/s for both encode and decode. Run with `cargo test --release -p hollow_core erasure::tests::bench_throughput -- --ignored --nocapture`.

---

## placement.rs — Deterministic Shard Placement

File: `rust/hollow_core/src/vault/placement.rs`

### ShardPlacement Struct

Output type: `{ shard_index: u16, target_peer: String, shard_key: String }`.

### placement:place()

Unified entry point. Branches on VaultMode:
- `FullReplication` -> `compute_full_replication_placements()`
- `ErasureCoding { k, m }` -> `compute_shard_placements(content_id, k+m, members, pledges)`

Pure function. No I/O, no DB. Fully deterministic given the same inputs.

### placement:compute_full_replication_placements()

Every member with non-zero pledge stores the full file (shard_index=0). Members are sorted alphabetically for determinism. All receive the same shard_key (SHA-256 of content_id + index 0).

### placement:compute_shard_placements()

XOR-distance placement with pledge-weighted caps. For each shard index 0..n:

1. Compute shard_key = `content_store:shard_key(content_id, shard_index)` (SHA-256 of content_id bytes + shard_index as BE u16).
2. For each eligible member, compute XOR distance = `SHA-256(shard_key) XOR SHA-256(peer_id)`.
3. Sort members by XOR distance ascending (closest first).
4. Pick the closest member whose assignment count hasn't exceeded their cap.

**Pledge-weighted caps:** Each member's cap = `ceil(n * pledge / total_pledge)`, minimum 1, summed as `u128`: a member sets its own pledge to any number. Read pledges ONLY through `ServerState::pledges_by_member` / `get_storage_pledge` (at most `MAX_STORAGE_PLEDGE`, 1 PiB; guard `vault_gates_stay_wired`), since an uploader and a reader who read them differently look for a shard at different members. `honest_pledges_place_as_0_15_2_does` pins the placements by digest: change the rule and older members look in the wrong place. This means members who pledge more storage capacity get assigned proportionally more shards.

**Zero-pledge exclusion:** Members with pledge == 0 are filtered out entirely.

**Fallback:** If all eligible members are at cap (rounding edge case), assigns to the closest member regardless of cap.

**Determinism:** Members are sorted alphabetically before processing, ensuring identical results across all peers.

---

## pipeline.rs — Upload/Download Pipeline

File: `rust/hollow_core/src/vault/pipeline.rs`

### VaultManifest Struct

Describes a vault-stored file. Contains the AES decryption key. Encrypted with MLS group key before broadcast, stored in SQLCipher at rest.

Fields: `content_id`, `encryption_key` (32-byte AES key, hex-encoded), `nonce` (12-byte AES-GCM nonce, hex-encoded), `original_size: u64`, `k: u16` (0 = full replication sentinel), `m: u16` (0 = full replication sentinel), `shard_count: u16`, `file_name`, `mime_type`, `storage_tier`, `created_at: i64`, `creator_peer_id`, `channel_id`, `message_id` (#[serde(default)] for backward compat), `shard_hashes` (per stored erasure shard, empty under replication).

`shape_refused()` (HOL-SEC-270): a manifest whose `original_size` is over the 34 MB send limit, or whose erasure geometry no upload makes (k = 0 with m > 0, `shard_count` != k + m, k + m over the widest `compute_adaptive_params` geometry, hashes neither empty nor k + m), is refused at live ingest (`ingest_vault_manifest`), bundle import (`bundle_manifest_refused`), download start (`local_shards`, a user-facing error) and repair planning (`compute_repair_plan`). Replication (k = m = 0) leaves `shard_count` unjudged (manifests wrote 0, some tests 1): its one copy is pinned by the content id. It bounds the geometry; `shard_len_bound(si)` bounds each shard's bytes: `original_size` + the AES-GCM tag under replication, else `erasure::packed_shard_len` (the exact length `encode` packs, header serialized the same way, a 64-hex hash; a shard from before `shard_sha256` is shorter). A creator pins its own shard hashes, so a pinned hash proves which bytes, never how many: every shard pull records that bound with its stream id in `vault_ops::stamp_shard_ask` (process-wide book, 512 entries, oldest out, read by `shard_stream_ceiling` for the relay lane and by Dart through the sync FFI `webrtc_shard_stream_ceiling` for the data channel), and `shard_bytes_refused` refuses a larger copy once the manifest is held. Trap: the bound trusts `original_size` = the plaintext length the upload encrypted (`vault_upload_file`); a manifest builder that sets it otherwise makes its own honest shards unloadable. A stream refused at its ceiling leaves that download waiting on the shard; the holder is not refuted.

### UploadPlan Struct

Contains everything needed to distribute a file: `manifest: VaultManifest`, `shards: Vec<(u16, Vec<u8>)>` (indexed by shard_index), `placements: Vec<ShardPlacement>`, `content_id: String`.

### AES-256-GCM Helpers

- `pipeline:aes_generate_key_nonce()` — generates random 32-byte key + 12-byte nonce via `getrandom` WITHOUT encrypting. Returns `([u8; 32], [u8; 12])`. Used by the vault-only file send path (6+ members, non-image) where only the key/nonce are needed for the FileHeader — the actual encryption happens later in the vault upload path.
- `pipeline:aes_encrypt(plaintext)` — generates random 32-byte key + 12-byte nonce via `getrandom`, encrypts with `aes_gcm::Aes256Gcm`. Returns `EncryptedFile { ciphertext, key, nonce }`.
- `pipeline:aes_decrypt(ciphertext, key, nonce)` — decrypts AES-256-GCM. Used by download pipeline.

### pipeline:prepare_upload()

Pure function — no I/O, no network. The caller provides pre-encrypted data (ciphertext + key + nonce) and the pre-computed content_id. Steps:

1. `adaptive:determine_tier(mime_type)` — determines storage tier.
2. `adaptive:compute_adaptive_params(members.len())` — determines VaultMode.
3. Branches on mode:
   - **FullReplication:** Single shard at index 0 containing the full ciphertext. k=0, m=0, shard_count=0 (sentinels).
   - **ErasureCoding:** Applies `adaptive:apply_tier_multiplier()` to adjust m, then calls `erasure:encode()` to produce k+m packed shards. Calls `placement:place()` to determine shard targets.
4. Builds VaultManifest with all metadata.
5. Returns UploadPlan.

### pipeline:reconstruct_file()

Reconstructs a file from its manifest and collected shards:

1. Decodes AES key (32 bytes) and nonce (12 bytes) from manifest hex strings.
2. **Replication mode (k=0, m=0):** Takes the first available shard as the full ciphertext.
3. **Erasure mode:** Calls `erasure:decode()` with the packed shard array.
4. Decrypts the ciphertext with `aes_decrypt()`.
5. Returns plaintext bytes.

### Vault Cache

Decrypted files are cached in `~/.hollow/vault_cache/{content_id}.{ext}`.

- The vault cache has no cap of its own since 0.16: the media budget (`node/media_budget.rs`) counts and evicts it with the other server media.
- `pipeline:vault_cache_dir()` — returns path, creates directory if needed.
- `pipeline:cache_path(content_id, ext)` — deterministic cache file path.
- `pipeline:check_cache(content_id, ext)` — returns Some(path) if file exists on disk.
- `pipeline:write_to_cache(content_id, ext, data)` — writes decrypted data to cache, returns path.

### Utility Functions

- `pipeline:mime_from_ext(ext)` — maps common extensions to MIME types. Fallback: "application/octet-stream".
- `pipeline:ext_from_filename(name)` — extracts lowercase extension. Fallback: "bin".

---

## content_store.rs — Shard Persistence Layer

File: `rust/hollow_core/src/vault/content_store.rs`

### StorageTier Enum

Two variants: `Standard` (images, documents, files) and `Low` (voice recordings). Serializes to "standard"/"low". `from_str()` defaults unknown values to Standard.

### ShardRecord Struct

Mirrors a `vault_shards` DB row: `shard_key`, `server_id`, `content_id`, `shard_index: u16`, `k: u16`, `m: u16`, `shard_size: u64`, `total_data_size: u64`, `stored_at: i64`, `last_verified: Option<i64>`, `storage_tier: StorageTier`, `data_hash: String`.

### PlacementRecord Struct

Tracks which peer should store which shard: `content_id`, `shard_index: u16`, `target_peer`, `server_id`, `shard_key`, `stored_at: i64`, `confirmed: bool`.

### Pure Functions

- `content_store:content_id(data)` — SHA-256 of data bytes, hex-encoded (64 chars). Canonical content identifier.
- `content_store:shard_key(content_id, shard_index)` — SHA-256(content_id_bytes || shard_index as BE u16), hex-encoded. Used as DHT routing key and local filename.

### ContentStore Struct

Content-addressed storage layer. Manages shard files on disk and metadata in SQLCipher. Created with `ContentStore::open(db_path, passphrase, base_dir)`.

### SQLCipher Tables

Created on `open()`:

**vault_shards** (PRIMARY KEY: shard_key):
- shard_key TEXT, server_id TEXT, content_id TEXT, shard_index INTEGER, k INTEGER, m INTEGER, shard_size INTEGER, total_data_size INTEGER, stored_at INTEGER, last_verified INTEGER (nullable), storage_tier TEXT (default 'standard'), data_hash TEXT
- Indices: `(server_id, content_id)`, `(server_id, storage_tier)`

**vault_placement** (PRIMARY KEY: content_id, shard_index):
- content_id TEXT, shard_index INTEGER, target_peer TEXT, server_id TEXT, shard_key TEXT, stored_at INTEGER, confirmed INTEGER (default 0)
- Indices: `(server_id)`, `(target_peer)`

**vault_manifests** (PRIMARY KEY: content_id):
- content_id TEXT, server_id TEXT, channel_id TEXT, manifest_json TEXT, k INTEGER, m INTEGER, original_size INTEGER, storage_tier TEXT (default 'standard'), created_at INTEGER, creator_peer_id TEXT
- Indices: `(server_id)`, `(server_id, created_at)`

**vault_heard_manifests** (PRIMARY KEY: file_id, source; index content_id): file_id, source, content_id, server_id, channel_id, manifest_json, heard_at. A card's CANDIDATE manifests: one per giving identity (a member that handed it by channel sync, or its creator beside another creator's manifest), at most `MAX_CARD_CANDIDATES` (4) per card, read only by that card's own downloads (see "Manifests handed over by channel sync"). A pre-release table without `source` is dropped at open (unproven rows, asked again).

**vault_member_status** (PRIMARY KEY: peer_id, server_id):
- peer_id TEXT, server_id TEXT, last_seen INTEGER

### Disk Layout

Shard files live at `{base_dir}/{sanitized_server_id}/{sanitized_shard_key}.shard`. The base_dir is typically `~/.hollow/vault/`. `sanitize_path_component()` keeps only alphanumeric, hyphen, underscore. In a backup or link snapshot the pieces lie loose (`vault/<key>.shard`) and the landing files them by row, see `rust_ffi_crdt_storage` "Backup and Restore". A row without its piece (a backup made up to 0.15.2) is dropped by the integrity check at every fresh relay connect. An app up to 0.15.2 leaves a newer backup's pieces loose; `settle_loose_pieces` files or erases them at the next node start.

### Shard Operations

- `content_store:ContentStore::store_shard(server_id, cid, shard_index, k, m, total_data_size, tier, data)` — computes shard_key from (cid, shard_index), computes SHA-256 data_hash, writes data to disk, inserts/replaces metadata in vault_shards. Returns shard_key.
- `content_store:ContentStore::read_shard(server_id, shard_key)` — reads data from disk, looks up expected data_hash from DB, verifies SHA-256 match. Updates last_verified timestamp on success. Returns error on integrity failure ("expected X, got Y").
- `content_store:ContentStore::read_shard_unchecked(server_id, shard_key)` — reads data from disk without integrity check. Performance path used in download pipeline.
- `content_store:ContentStore::delete_shard(server_id, shard_key)` — removes file from disk, deletes DB record.
- `content_store:ContentStore::delete_content(server_id, cid)` — collects all shard_keys for the content, deletes files and DB records. Returns count deleted.
- `content_store:ContentStore::has_shard(shard_key)` — DB existence check.
- `content_store:ContentStore::get_shard_record(shard_key)` — full metadata lookup from DB.
- `content_store:ContentStore::mark_verified(shard_key)` — updates last_verified to now.

### Listing and Stats

- `content_store:ContentStore::list_shards(server_id)` — all shards for a server, ordered by (content_id, shard_index).
- `content_store:ContentStore::list_content_shards(server_id, cid)` — shards for one content item, ordered by shard_index.
- `content_store:ContentStore::total_storage_used(server_id)` — SUM(shard_size) in bytes.
- `content_store:ContentStore::total_manifest_size(server_id)` — SUM(original_size) from manifests. Represents total logical data, not local shard size.
- `content_store:ContentStore::total_storage_used_all()` — SUM(shard_size) across all servers.
- `content_store:ContentStore::verify_server_shards(server_id)` — integrity-checks every shard for a server via `read_shard()`. Returns list of shard_keys that failed (corrupt or missing).

### Placement Tracking

- `content_store:ContentStore::save_placements(server_id, cid, placements)` — INSERT OR REPLACE for each ShardPlacement.
- `content_store:ContentStore::load_placements(cid)` — ordered by shard_index.
- `content_store:ContentStore::confirm_placement(cid, shard_index)` — sets confirmed=1.
- `content_store:ContentStore::delete_placements(cid)` — deletes all for a content item.
- `content_store:ContentStore::list_server_placements(server_id)` — all placements for a server, ordered by (content_id, shard_index).
- `content_store:ContentStore::unconfirmed_placement_count(cid)` — count of unconfirmed placements.
- `content_store:ContentStore::count_confirmed_shards(content_id)` — count of confirmed placements.

### Manifest Tracking

- `content_store:ContentStore::save_manifest(server_id, channel_id, manifest)` — serializes VaultManifest to JSON, INSERT OR REPLACE.
- `content_store:ContentStore::load_manifest(cid)` — returns Option<VaultManifest>.
- `content_store:ContentStore::list_manifests(server_id)` — ordered by created_at DESC.
- `content_store:ContentStore::list_channel_manifests(server_id, channel_id)` — filtered by channel, ordered by created_at DESC.
- `content_store:ContentStore::delete_manifest(cid)` — returns bool (true if row existed).
- `content_store:ContentStore::find_expired_manifests(server_id, before_timestamp)` — for retention enforcement.

### Channel File Retention

- `content_store:ContentStore::find_expirable_channel_files(server_id_prefix, before_timestamp)` — queries the `files` table (not vault_shards) for channel files matching `context_id LIKE {server_id}%` that are completed, not expired, and created before the given timestamp. Returns `Vec<(file_id, Option<disk_path>)>`.
- `content_store:ContentStore::mark_file_expired(file_id, expired_at)` — sets expired_at on the file record.

### Member Status Tracking

- `content_store:ContentStore::update_member_last_seen(server_id, peer_id, timestamp)` — INSERT OR REPLACE into vault_member_status.
- `content_store:ContentStore::load_member_statuses(server_id)` — returns Vec<(peer_id, last_seen)>.

---

## vault_ops.rs — Swarm Command Handlers

File: `rust/hollow_core/src/node/vault_ops.rs`

All handlers are `pub(crate) async fn` called from swarm.rs match arms. They take individual state parameters (no SwarmContext struct).

### vault_ops:handle_vault_upload_file()

Orchestrates file upload to the vault. Called when the Dart side sends `NodeCommand::VaultUploadFile`. Receives pre-encrypted ciphertext, AES key, AES nonce, content_id, and metadata.

**Upload flow:**

1. Reads server state to get members list and storage pledges.
2. **Upload guard:** Computes which members are online via `peer_is_reachable()`. If not enough online for erasure coding (online < k+m), falls back to full replication among online members only. Logs warning and emits `VaultUploadReplicationFallback` event.
3. Calls `pipeline:prepare_upload()` once to create the UploadPlan (shards + placements + manifest). The plan is returned from the closure and reused for both local storage and remote distribution (no second call).
4. Opens ContentStore, stores local shards (those placed on self), saves placements and manifest to DB. Any of these failing (a full disk) drops what was stored and fails the upload.
5. **Remote shard distribution:** For each placement targeting a remote peer:
   - Sends `MessageEnvelope::ShardStore` metadata via MLS (targeted to peer) or Olm fallback. The `data` field is empty (data comes via binary stream).
   - Calls `file_handler:stream_to_peer_bytes()` to stream shard bytes directly from memory (WS path avoids disk; WebRTC writes temp file for Dart).
   - First `handle_vault_upload_prepared` asks `channel_uses_subgroup` again: the encode ran off the loop. A channel restricted meanwhile (or a server we left) sends nothing, drops the local shards, placements and manifest, and emits `VaultUploadFailed`. So does an upload whose caller stopped waiting (`ended.is_closed()`, after 60 s in `api::crdt::vault_upload_file`): the app called the file not sent, and Try again uploads it anew. So does one that would leave whole copies with the members online (`fallback_info`) or too few shards (`lands_whole`: fewer than k different ones would land, or nobody pledges room), while the sender still holds the file whole. A linked card asks only the vault, and a reader works the holders out over ALL members (`placements_for`), so one who was away asks the wrong people about a fallback's copies: such a card must not be linked. A video's card names its content from the start, so its fallback upload goes out and those who were away get it from its author (below). A restricted one says `UPLOAD_LOST` when the sender keeps no whole copy for members to pull (a video, not posted yet) (`w2files_a_channel_restricted_during_the_upload_sends_nothing_and_says_so`). An upload whose post was deleted meanwhile, or whose server the relay refuses, ends the same way (sr-t0).
7. **Manifest broadcast:** Sends `MessageEnvelope::VaultManifestBroadcast` over MLS on the channel's relay ring, plus the Olm copy to online leafless devices.
8. Links vault content_id to the file record in MessageStore via `set_file_content_id(message_id, content_id)`. The sender keeps its whole copy; for a video `keep_whole_video` wrote it before the shards (step 4).
9. Answers the waiting FFI call (`ended`) and emits `NetworkEvent::VaultUploadComplete`. Every failure goes through `upload_failed`, which answers it too.

### vault_ops:handle_vault_download_file()

Orchestrates file download from the vault. Called when Dart sends `NodeCommand::VaultDownloadFile`.

**Download flow:**

1. Opens ContentStore, loads manifest by content_id.
2. Extracts file extension, checks vault cache first — returns immediately if cached.
3. Collects local shards for the content.
4. **Replication mode (k=0, m=0):** If a local shard exists, it IS the full ciphertext. Calls `pipeline:reconstruct_file()`, writes to cache, emits `VaultDownloadComplete`.
5. **Erasure mode:** Assembles k+m Option slots. For each local shard, reads data via `read_shard_unchecked()` and places in the correct index.
   - If available >= k: reconstructs locally, writes to cache, done.
   - If available < k: needs remote shards. Loads saved placements (or recomputes deterministically from server state if non-uploader). Identifies missing indices. For each missing shard whose target peer is reachable, sends `MessageEnvelope::ShardRequest` via MLS or Olm. Tracks in `pending_vault_downloads` map: `content_id -> (server_id, k, requested_count)`.
   - What no placed holder can give is asked of the file's author (`plan_asks`, below). If that still falls short, the placed holders who are online are asked all the same, but the download is not registered as pending: `VaultDownloadFailed` goes out at once, what they send lands under the pledge, and the next press adds to it (0.15.2 did this too; the first cut of 0.15.3 asked nobody, and a file whose holders are never here together stopped opening: `vk_holders_online_one_after_another_open_a_file`). The failure ends with why the author gave nothing (`AUTHOR_OFFLINE`, `AUTHOR_HAS_NONE`, `AUTHOR_SILENT`; Dart matches the words, `vaultFailureLine`).

**Note on placement recomputation:** Non-uploaders may not have saved placements. The handler recomputes them deterministically using `adaptive:compute_adaptive_params()` + `placement:place()` with the current server state members and pledges.

### Shards from the author (0.15.3, track vault-keep)

Gates: wiki `security_write_gates` §116.

Shards for members offline at the upload never arrive, and readers work the holders out over TODAY's members, so on a server of 20 with 12 online most files could not be rebuilt. Now the author keeps every file whole and makes shards again on demand. No wire change: an ordinary `ShardRequest` / `ShardResponse`; a 0.15.2 author answers `found: false`.

- **Asking.** `plan_asks`: placed holders first, then the online devices of `manifest.creator_peer_id` (`author_devices`: a current member, not blocked, not this device; our own other devices when we are the author), one device at a time, at most `AUTHOR_PIECES_AT_ONCE` (4) in flight. A device that lacked a shard, stayed silent (`AUTHOR_SILENT_AFTER`, 30 s: it splits first) or sent a wrong one is not asked again until the next press (`PullBook.passed` is by DEVICE).
- **Serving.** `handle_shard_request` queues what we do not hold (`RemadeShards`, 8 asks per identity, 128 in all, the heaviest identity gives way) and `serve_remade` (at once, then every 500 ms sweep) splits one file at a time off the loop. ONE split file stays in memory for 30 s (about 51 MB at most), none on a phone in the background.
- **One share per identity.** `shard_admits` judges every shard answer, held or made again, before the split and again before the bytes: 16 sends and 272 MB per identity over BOTH lanes (`file_serves::share_of`), our own devices exempt; whole files asked for are counted apart on the data channels. A data channel that takes nothing leaves a temp in `files/` for every shard handed to it, so both lanes count. Past the share: silence, like a busy relay. A shard already streaming over the relay to that device is answered `found` again without a second stream (`ShardAdmit::Coming`): Stop forgets the asks, so the second press needs the answer, not the bytes. `file_handler::drop_outlived_sends` (500 ms sweep) forgets data-channel sends Dart never reported ended, 10 min for an asked shard, 1 h for any other.
- **The gate is `own_copy_for`**, asked when the ask comes AND right before the bytes leave: our manifest, asker not blocked, server not denied by the relay, a member, and at least one post of OURS naming the content in a channel they may read NOW, not expired and not deleted (a deleted one still counts for our own devices). A shard of the file that lies here is judged by `shard_serve_refused` when this refuses. Judged per post, so the same content in two channels neither leaks through the closed one nor is refused because of it.
- **Key and nonce are reused, so `pipeline::encrypt_again` returns the ciphertext only when it hashes to the content id.** It is the only function that seals with a manifest's key; never add another, never send a shard cut before that check.
- **The kept video**: `files/{cid}.{ext}`, `files.kept_video` on the poster row, exactly the encrypted bytes. The poster is posted after the upload, so `sweep_unposted_videos` (30 min) removes one whose post never came and notes one that missed its note. `own_whole_file` also plays our own files from here, never from shards.
- **Pulled shards are not ours to hold.** They land as k = m = total = 0, pass the pledge while a download waits for them (`downloading`), count in `total_storage_used` as long as they lie here, and go once the file is rebuilt (`release_opened`). Those of a file that has not opened wait for its other holders: `release_pulled` (30 min sweep, which also reclaims what older versions left) drops them 30 days after the file's last new shard, once its file lies in the cache, or past 256 MB (half our pledge if less) in one server, the files longest without a new shard first and never the newest. Never one a saved or today's placement names us for, nor of a running download. A migrated shard carries `HELD_FOR_OTHERS` for that reason.
- **Stop** (`cancel_file_request` with the card's id) ends the pull in the node (`stop_download`), so the author is not asked after it.

### vault_ops:handle_delete_vault_content()

Deletes vault content. Requires `MANAGE_SERVER` permission.

1. Permission check via `server_state.has_permission()`.
2. Opens ContentStore, calls `delete_content()` (removes local shards) and `delete_placements()`.
3. Broadcasts `MessageEnvelope::ShardDelete` via MLS or Olm to all server members.
4. Emits `NetworkEvent::ShardDeleted`.

### vault_ops:handle_request_shard_from_peer()

Sends a `MessageEnvelope::ShardRequest` to a specific peer. Checks reachability first. Uses MLS targeted send if in group, Olm fallback otherwise. Emits `ShardRequestFailed` if peer not reachable.

### vault_ops:handle_store_shard_on_peer()

Sends a shard to a specific peer. Sends ShardStore metadata envelope (MLS or Olm), streams shard data directly from memory via `file_handler:stream_to_peer_bytes()`. Emits `ShardStoreFailed` if peer not reachable.

### Incoming Envelope Handlers

These handle `MessageEnvelope` variants received from other peers via MLS or Olm:

**vault_ops:handle_envelope_shard_store()** — receives ShardStore metadata. Validates sender is server member. If `chunks == 0 && data.is_empty()`: streamed shard, registers in `pending_shard_streams` map (key = `{cid}:{si}`) for binary WS stream arrival. If `chunks == 0 && data` non-empty: inline shard (base64), decodes and stores via ContentStore. Sends `ShardStoreAck` back via MLS.

**vault_ops:handle_envelope_shard_chunk()** — legacy no-op. Logs and ignores.

**vault_ops:handle_envelope_shard_store_ack()** — processes ack from peer. Emits `NetworkEvent::ShardStoreAckReceived` with success/failure.

**vault_ops gates (HOL-SEC-024, 2026-09-27):** the per-envelope MLS handlers are gone. `shard_write_refused` (member, shard not held, pledge) guards every shard write in the Olm arms; `shard_serve_refused` guards `ShardRequest` (member who can read the file's channel when the manifest is known; not a blocked one, not for a server the relay refuses; not our own device = refused when every post of the content we know in that server is deleted, `only_deleted_posts`: linked cards, posters, candidates' cards, the manifest's own post; the shard key must be the shard's own); `handle_shard_delete` is the one delete rule for both transports (member with Manage Server, override-aware, placements only in that server); `ingest_vault_manifest` takes a manifest only from the member named as creator, never over another creator's, with a 64-hex content id, and relinks only that creator's file cards. A `ShardStoreAck` confirms a placement only from its target. `handle_vault_upload_file` refuses a restricted channel.

**Shard bundle import (`.hollow-shards`, HOL-SEC-206, 0.14):** a bundle names no sender, so `api/archive.rs::import_server_shards` judges it against what this device holds. The whole bundle is first bounded (`check_shard_bundle`: index, manifest 16 MiB, each shard at most the bundle's size, all together max(64 MiB, 4 x size)); an overrun refuses it before anything is stored. For a server we hold and are in, a manifest only FILLS (`ContentStore::fill_manifest`, `INSERT OR IGNORE`) after `bundle_manifest_refused` judges it like a live one (creator a current member whose file card we hold, a readable non-restricted channel, a well formed content id); it relinks no file card. For a server we left, no manifest lands. A shard lands only under the server its HELD manifest names, through `shard_write_refused` + `shard_bytes_refused(.., pulling = true)`, as exactly the bytes that manifest pins; k/m/size come from the held manifest, never the bundle.

**vault_ops:handle_envelope_shard_migrate()** — receives a migrated shard (rebalancing). Validates sender is server member. Decodes base64 shard data, stores via ContentStore with tier=Standard and k=0,m=0,total_size=`HELD_FOR_OTHERS` (0 there means a shard we pulled for ourselves).

---

## rebalancer.rs — Under-Replication Detection and Repair

File: `rust/hollow_core/src/vault/rebalancer.rs`

### Data Types

- `UnderReplicatedContent` — content at risk: `content_id`, `server_id`, `k`, `available_count`, `total_count`, `missing_indices`.
- `RepairPlan` — plan to fix under-replication: `content_id`, `server_id`, `missing_indices`, `available_shards: Vec<(shard_index, peer_id)>`, `new_targets: Vec<(shard_index, peer_id)>`.
- `ShardMigration` — move shard between peers: `content_id`, `shard_index`, `from_peer`, `to_peer`, `shard_key`.

### rebalancer:scan_under_replicated()

Scans all manifests for content that has fewer confirmed+online shard holders than needed.

- **Erasure-coded content (k > 0):** Counts placements where `confirmed == true AND target_peer in online_peers`. If count < k, content is under-replicated. Missing indices = all indices 0..n where no confirmed+online placement exists.
- **Full-replication content (k=0, m=0):** Counts confirmed+online placements. If count < 2 (and total placements >= 2), content is under-replicated.

Returns `Vec<UnderReplicatedContent>`.

### rebalancer:compute_repair_plan()

Given a manifest, its placements, online peers, members, and pledges, computes how to fix under-replication.

1. Identifies available shards (confirmed + target online).
2. For erasure-coded content: if available < k, returns None (can't reconstruct, repair impossible).
3. Identifies missing shard indices.
4. Recomputes full placement using `placement:compute_shard_placements()` to determine new targets for missing indices.
5. Returns RepairPlan with available_shards (for reconstruction source) and new_targets (where to store repaired shards).

### rebalancer:compute_migration_plan()

Computes shard movements when membership changes (e.g., new member joins). Compares old PlacementRecords with newly computed ShardPlacements. For each shard index where the target_peer differs between old and new, emits a ShardMigration entry.

Used when: a new member joins and the XOR-distance-based placement shifts some shards to them for better distribution.

---

## recovery_pool.rs — Evidence Recovery Protocol

File: `rust/hollow_core/src/node/recovery_pool.rs`

Manages cooperative shard gathering for ex-members of dead/disbanded servers. Members pool their locally stored shards to reconstruct as many files as possible.

### Data Types

- `MemberInventory` — a member's local shard inventory: `manifest_ids: Vec<String>`, `shards: HashMap<String, Vec<u16>>` (content_id -> shard indices).
- `TransferAssignment` — single transfer in the plan: `content_id`, `shard_index`, `source_peer`, `dest_peer`.
- `PoolStatus` — dashboard summary: `total_files`, `reconstructable`, `partial`, `no_shards`, `progress_pct`.
- `ManifestMeta` — manifest metadata: `k`, `m`, `total_data_size`, `storage_tier`, `file_name`.

### RecoveryPoolState Struct

State of an active recovery pool:

- `server_id`, `token`, `room` (a hash of the token, HOL-SEC-067), `is_initiator`, `local_device`
- `members: HashMap<String, MemberInventory>` — all pool participants and their inventories, keyed by DEVICE id (ours too; session 32: our own entry used to be keyed by master, so on real installs, device != master, nodes disagreed on the coordinator and no transfer ever ran)
- `all_manifest_ids: HashSet<String>` — union of all known manifest content_ids
- `file_k_values: HashMap<String, u16>` — k value needed for each file's reconstruction
- `manifest_meta: HashMap<String, ManifestMeta>` — full metadata per file
- `received_shards: HashSet<(String, u16)>` — shards received during this session
- `reconstructed: HashSet<String>` — files successfully reconstructed

### RecoveryPoolState Methods

- `recovery_pool:RecoveryPoolState::new()` — initializes with local peer's inventory. Sets up members map with self.
- `recovery_pool:RecoveryPoolState::add_member(peer_id, inventory)` — adds peer, merges their manifest_ids into all_manifest_ids; returns whether the device is new (a joiner hears two welcomes per member, the UI lists it once).
- `recovery_pool:RecoveryPoolState::own_inventory()` — our own entry.
- `recovery_pool:RecoveryPoolState::remove_member(peer_id)` — removes peer from pool.
- `recovery_pool:RecoveryPoolState::mark_shard_received(content_id, shard_index)` — records shard receipt.
- `recovery_pool:RecoveryPoolState::mark_reconstructed(content_id)` — marks file as done.
- `recovery_pool:RecoveryPoolState::compute_status()` — computes PoolStatus. Categorizes files as reconstructed, partial (at least one shard in pool), or no_shards (zero shards in pool).
- `recovery_pool:RecoveryPoolState::compute_transfer_plan()` — determines which shards to send where. For each unreconstructed content_id, builds a map of shard_index -> holder peers. For each shard, the first holder is designated as source. Assigns transfers to every other pool member who doesn't have that shard (including peers with zero shards for this content). Returns Vec<TransferAssignment>.
- `recovery_pool:RecoveryPoolState::room_code()` — the pool room, named by a hash of the token (HOL-SEC-067), so the relay never sees the token.
- `recovery_pool:RecoveryPoolState::coordinator()` / `is_coordinator()` — lowest DEVICE id among all members. Deterministic coordinator election.
- `recovery_pool:RecoveryPoolState::populate_from_content_store(cs)` — reads all manifests for the server from ContentStore. Populates `manifest_meta` and `file_k_values` for erasure-coded files (skips full-replication files).

### recovery_pool:build_local_inventory()

Builds a MemberInventory from the local ContentStore for a given server. Lists all manifests (filtering to erasure-coded only for manifest_ids) and all local shards. Returns MemberInventory with content_id -> shard_index mapping.

### Recovery Pool Command Handlers (in vault_ops.rs)

**vault_ops:handle_initiate_recovery_pool():**
1. Joins a WSS relay room with code `"recovery:{server_id}:{token}"`.
2. Builds local shard inventory via `build_local_inventory()`.
3. Generates invite link: `hollow://recovery?server={server_id}&token={token}`.
4. Creates RecoveryPoolState (is_initiator=true), populates manifest metadata.
5. Emits `NetworkEvent::RecoveryPoolCreated` with invite_link.

**vault_ops:handle_join_recovery_pool():**
1. Joins the WSS relay room.
2. Builds local inventory.
3. Sends `HavenMessage::RecoveryHello` to the room (plaintext, not MLS) with manifest_ids and shard_inventory_json.
4. Creates RecoveryPoolState (is_initiator=false), populates manifest metadata.
5. Emits `NetworkEvent::RecoveryPoolJoined`.

**vault_ops:handle_stop_recovery_pool():**
1. Takes the pool state (Option::take).
2. Broadcasts `HavenMessage::RecoveryStop` to the room.
3. Leaves the WSS relay room.
4. Emits `NetworkEvent::RecoveryPoolStopped`.

---

## Network Protocol — MessageEnvelope Variants

All vault-related MessageEnvelope variants (defined in `node/types.rs`):

| Variant | Direction | Purpose |
|---------|-----------|---------|
| `ShardStore { sid, cid, si, sk, k, m, total_size, tier, data, chunks, target }` | uploader -> holder | Shard storage metadata. data="" means binary stream follows |
| `ShardStoreAck { sid, cid, si, ok, err, target }` | holder -> uploader | Confirms shard receipt |
| `ShardDelete { sid, cid }` | admin -> all | Delete all shards for content |
| `ShardRequest { sid, cid, si, sk, target }` | downloader -> holder | Request a specific shard |
| `ShardResponse { sid, cid, si, data, chunks, found, target }` | holder -> downloader | Shard response metadata. data="" means stream |
| `ShardMigrate { sid, cid, si, sk, data, target }` | old holder -> new holder | Rebalance shard transfer (base64 data) |
| `VaultManifestBroadcast { sid, cid, chid, manifest }` | uploader -> all | The manifest JSON, sealed to the server's group on the channel's relay ring (`send_mls_broadcast_topic`), where the file's card rides too, so a member away at the post can get both in the catch-up (`w2files_a_member_away_at_the_post_can_still_download_a_vaulted_file`). That needs ALL of: catch-up on for the server, the ring still holding the frame (not expired, not evicted), a leaf in the group at the post, the MLS epoch unmoved until the replay (a commit catch-up lands after it and replays nothing), and no post more than 30 minutes younger already stored by a push fetch (the replay window starts 30 minutes before the newest stored row). Past those, channel sync hands it over with the card (`SyncFileMetaItem.vm`, 0.15.3, below). Through 0.15.1 it was a live-only room broadcast, which nobody away ever got |

All variants with `target: Option<String>` support MLS targeted delivery. Since HOL-SEC-024 (2026-09-27) only `ShardDelete` and `VaultManifestBroadcast` are taken over MLS; the rest are one peer to another over Olm and their MLS copies are ignored. `ShardChunk`, `ShardResponseChunk`, `ShardProbe` and `ShardProbeResponse` had no sender and were deleted. Every write passes `vault_ops::shard_write_refused`, serving `shard_serve_refused`, deletes `handle_shard_delete`, manifests `ingest_vault_manifest` (wiki `security_write_gates` §14).

### Manifests handed over by channel sync (0.15.3, track x2-vault)

The ring is not a manifest's only road. The channel sync responder (`ChannelSyncRequest` arm, after `sync_partner`) asks `hands_manifests_in` (channel known, no subgroup) and `build_channel_sync_batch_off_loop(.., hand_manifests)` runs `attach_handed_manifests`: each served card gets `SyncFileMetaItem.vm` = the manifest JSON, but only one held in `vault_manifests` (from its creator, never a candidate), whose home is this server and channel, whose creator is the card's author and whose `message_id` is the card's post (`manifest_to_hand`, at most `HANDED_MANIFEST_MAX` 16 KiB), and only while the page stays inside `SYNC_PAGE_WIRE_BYTES` (the room the built page leaves). A deleted post's card goes without its manifest, unless the asker is our own device. A newcomer gets the keys of files posted before it joined this way, as it gets those posts.

**Hearing (candidates).** `land_rows`/`land_desc_rows` collect `vm` only from rows ingest ACCEPTED, each as (its own card's file id, its post, JSON) (`PageLanded.handed`). After the commit, `hear_handed_manifests_off_loop` judges the channel on the loop (`channel_refuses_handover`: member who can see it, no subgroup) and hears the page in ONE transaction on a blocking thread: each manifest against the card WE STORED (`handed_manifest_refused`: card of this channel, committed id, same post, channel and author, a content id, `shape_refused`, a poster's own `vthumb.cid`, never a card already linked; pictures may, a vaulted picture's Save from the vault needs it), name/type/time/tier rewritten from the card (`as_the_card_says`), kept as the card's candidate from the page's SENDER identity (`ContentStore::hear_manifest`). A member's newer handover replaces only its own; another card's claim on the same content touches nothing here; the 5th member is refused unless it is the author (who takes the newest non-author's slot). It writes NOTHING to `files`, and `api::storage::press_vault_card` names LINKED content only (`Linked`), so a card with nothing to pull by keeps its FileRequest path (`NotVaulted`, a small server's working download) until a rebuild links it.

**Rival creator manifests (N5, HOL-SEC-024 follow-up).** `ingest_vault_manifest` saves a creator's live manifest only when it is FIRST for its content (no manifest held, no card of another post linked to it) or the same creator's same post again. Otherwise it never replaces the held one: it becomes a candidate of the creator's own card(s), source = the creator. Before this, the first creator's manifest per content id kept the real one out for good (released 0.12.0 to 0.15.2). A manifest that lands in force relinks its creator's own cards and drops only THOSE cards' candidates.

**Downloading by a candidate (ONE press).** Only a person's press starts it: Dart's Download (or Save from the vault) calls `press_vault_card` (its only caller is `startManualAttachmentDownload`, source-guarded), which answers `Linked(cid)` from the card's link, else sends `NodeCommand::VaultCardPressed { reply }` and waits up to 12 s. `handle_card_pressed`: a card with a live candidate (author's first, then the first heard: `card_candidate`) answers `Pulling(cid)`, registers a heard pull (`note_heard_pull`, process-wide `cid -> (card, source)`, 10 min, capped 512) and starts `handle_vault_download_file`; Dart then only WAITS for that cid's `VaultDownloadComplete`/`VaultDownloadFailed` (`fetchVaultFile(pulling: true)`, the failure judged against the download's state from before the press), which land only after the rebuild proved the candidate and linked the card. A card with none asks a member (below) and its press PARKS in `ShardAsks.presses` (one per card, a second replaces the first, 32 at most) until `due_presses` (the 500 ms sweep) sees the answer gave the card a candidate (it presses again: `Pulling`) or `PRESS_WAIT` (10 s) ends it as `NotVaulted` (Dart then asks the holder as before). The card shows "Requesting..." from the press on, never "unavailable" while the vault works. A poster press is `VaultDownloadFile` on the video's cid: `poster_pressed` registers a poster's candidate. `download_manifest(cid)` goes by the registered candidate (its `shard_hashes` cleared: a sender's pins would delete honest held shards), else `vault_manifests`. While a candidate is pulled, `shard_bytes_refused` judges arriving shards by it (through `download_manifest`), never by the pins of another creator's first-come manifest. Shard serving, repair, rebalance, recovery pools and the sync responder never see a candidate.

**Proof.** Both rebuild sites go through `rebuild_checked`. For a candidate: `pipeline::rebuild_ciphertext` first (a failure is the shards' or the geometry's: under a candidate only copies THIS download asked for, `PullBook.asked`, may be deleted and pulled again, never one held before it; with none to blame the candidate goes), then the key, then `promote_heard`: `original_size` = the length, THAT card accepts the plaintext (`content_refused`; a poster by `vthumb.cid`), pins kept only if an encode gives the same, then `file_commit::vault_plaintext_judged(.., Some(card), unlink)`: every OTHER linked card that refuses the bytes is UNLINKED, never a veto. The proven manifest is filled, or REPLACES a held one of another creator or another key; that card alone is linked; its candidates go. A download that unlinked anyone completes nothing (`VAULT_RECHECK`: the person may have pressed that card); the next one stands. A candidate also goes when its pull ends with no shard here or on its way and every asked holder silent or lacking (`drop_unheld_candidate`), or the repull budget gives up. A linked download (no candidate) judges every linked card the same way (`vault_bytes_checked`): all refusing = forged.

**The cache is keyed by content alone.** `local_shards` re-judges a cache hit (`cache_judged`): a candidate's card is judged (and linked) against the cached plaintext only beside a manifest of ours; linked cards that refuse are unlinked (that try completes nothing). The FFI shortcut (`api::crdt::vault_download_file`) serves a cached file only while every linked card accepts it (`cached_vault_file_stands`, no unlinking), else the node judges.

**Dying.** A candidate reads only while its card is held, unexpired, not hidden and its post neither hidden (`channel_messages.hidden_at`, which sync sets without a deletions row) nor deleted (`HEARD_CARD_LIVE`); `sweep_heard_manifests` (30 min timer) deletes rows of cards gone or expired, of servers we left, and past the server's file retention; a deleted post's row loses its `manifest_json` (the key) and keeps its content id, by which `only_deleted_posts` judges a held shard.

**Asking (item a).** A press on a card with no candidate and no manifest asks for its post: `ask_card_manifests` sends the existing Ids-shaped `ChannelSyncRequest` (`history_peek::pinned_request`, `Slot::Aside`) to ONE member's device, never a legacy one, only for a card of an open channel we read in a server that vaults (`server_uses_vault`: 6+ members, 3 under `cfg(test)`), never a voice note (`card_lacks_manifest`). Each press asks the next member not yet asked: the author first, then by standing (`card_ask_order`, `standing::rank_masters`), round again once all were, never twice within `CARD_ASK_GAP` (10 s), 16 members and 512 cards remembered, forgotten an hour after the last ask (`next_card_asker`). Auto-pulls (`RequestFile`) never ask. The answer lands through `land_rows` like any page and the same hear gate judges it; the parked press then downloads by it (one tap).

Tests: harness `x2v_a_member_who_missed_a_commit_gets_the_manifest_by_sync`, `x2v_a_push_fetched_later_post_still_gets_the_manifest_by_sync`, `x2v_a_wrong_handed_manifest_costs_one_download_and_keeps_our_copy`, `x2v_a_card_held_without_its_manifest_asks_for_it` (helper `press_download` = Dart's press); unit (vault_ops) `a_handed_manifest_must_fit_the_card_its_author_signed`, `a_handed_manifest_links_its_card_only_once_the_card_accepts_the_file`, `rr_x2v_one_wrong_handover_never_keeps_the_right_one_out`, `rr_x2v_a_handover_never_breaks_another_files_download`, `a_handed_key_to_another_file_is_refused_by_the_card`, `a_bad_shard_never_drops_an_honest_handed_manifest`, `a_handed_manifest_takes_its_name_and_type_from_the_card`, `handed_manifests_go_with_their_card_and_server`, `handed_manifests_ride_inside_the_page_budget`, `a_proven_handed_manifest_keeps_only_pins_its_encode_gives`, `a_handed_manifest_only_fills_and_is_never_handed_on`, `a_card_keeps_a_few_candidates_one_per_member`, `a_card_press_walks_on_to_the_next_member`, `only_a_card_without_its_manifest_asks_for_it`, `a_restricted_channels_sync_answer_hands_no_manifest`, `a_failed_rebuild_by_a_handed_manifest_deletes_only_what_it_pulled`, `a_cached_file_stands_only_for_cards_that_commit_to_it`, `a_rebuild_unlinks_a_card_that_refuses_it_and_completes_nothing`, `a_poster_press_downloads_by_its_candidate`, `a_candidates_pull_judges_shards_by_the_candidate`, `a_squatting_manifest_and_its_card_give_way_to_the_proven_card`, `rr2_a_handed_content_nobody_holds_never_strands_the_card`, `rr2_a_claim_on_another_card_never_drops_an_honest_handover`, `rr2_a_live_manifest_for_another_files_content_never_keeps_the_real_one_out`; sync_handler unit `x2v_an_ascending_page_passes_its_handed_manifests_on`.

Old (0.14.0) receivers filter live topics to the open channel and ignore `vm`.

### Silent holders (0.15.3, track x2-vault)

A download asks one holder per missing shard; `ask_holders` skips a shard in flight (`ask_in_flight`: an ask younger than `SHARD_SILENT_AFTER`, or an answer whose bytes still stream, `note_shard_streaming(cid, si, holder)`, for up to `SHARD_STREAM_WAIT` 120 s) and any holder refuted or passed over. The streaming mark lives only while its registration does: every shard completion (stored, refused, dropped; relay lane and data channel alike) removes the `pending_shard_streams` entry first, and the swarm runs `settle_streams` right after each completion, BEFORE any repull, and on every sweep; `refute_holder` clears that holder's marks too. Without it a refused stream's fresh pull (HOL-SEC-117) asked nobody and the download hung (round-3 N2, harness `rr2_a_refused_shard_stream_is_asked_of_the_next_holder_at_once`). `quiet_pulls`, run from the 500 ms `stream_progress_timer` while a download is pending, passes over a holder whose ask is older than `SHARD_SILENT_AFTER` (8 s, 1 s in tests; the ShardResponse comes before the bytes, so a slow stream is not silence), whose stream never landed within `SHARD_STREAM_WAIT`, or that answered `found: false` (`holder_lacks_shard`), drops its ask (its late answer is then refused by `take_shard_ask`), and `walk_on_pending_download` asks the next holder (replication) or another index (erasure). The sweep reads only which shards are held (`shards_still_missing`, `has_shard`): it never loads shard bytes or rebuilds on the loop; arrivals rebuild on the stream completion path. The person's next press clears the passed set. Tests: `x2v_a_silent_vault_holder_costs_one_short_wait`, `x2v_a_vault_holder_without_the_shard_is_passed_over`, `rr_x2v_passing_a_silent_holder_never_pulls_a_shard_on_its_way_twice`, `rr2_a_refused_shard_stream_is_asked_of_the_next_holder_at_once`, `a_holder_that_answers_with_a_wrong_shard_is_not_asked_again` (fails at once, never by the harness timeout), unit `a_silent_or_empty_vault_holder_is_passed_over`, `a_settled_stream_frees_its_shard`, `rr2_a_landed_stream_no_longer_counts_as_on_its_way`. Dart's `fetchVaultFile` still gives up after 60 s.

**Pins never delete unproven (round 4).** A manifest's erasure pins, key and split are its sender's word (nobody signs a manifest; the first one heard stays in force). `gather_vault_shards` deletes a held copy only when its bytes are no longer those we stored (record hash) or, replicated, it is not the content (hash = content id, self-certifying). A copy an erasure pin contradicts is SET ASIDE (unused, kept): `slot_contested` (record hash vs pin, no byte read) lets an ASKED answer for that index past "already held" (`shard_write_refused(.., staged = true)`, ShardResponse inline and `handle_shard_stream_complete` with `pss.asked`), after `shard_bytes_refused`, into `ContentStore::stage_shard` (`vault/.staged/{shard_key}.shard`: never served, never counted, wiped at each process's first store open). Gather uses a staged copy only when it matches the pin; `shards_still_missing` counts a contested index as missing unless staged (`slot_usable`). After a rebuild that proved the manifest (ciphertext = content id, key opens it, card took it; both branches of `rebuild_checked`), `settle_proven` splits the ciphertext again: a held copy that is not its shard is deleted and the true shard written in its place, a staged answer becomes the held copy, the held manifest's pins become the proven ones; a copy that is a shard of this content under ANOTHER split (its own header names it, at most two splits tried) stays. After a failed rebuild, `drop_unpinned_shards` spares a copy whose header names another split or index, and a key that does not open a ciphertext that rebuilt is `RebuildFailed::File` (the manifest's fault). Trap: a staged answer is dropped on a failed rebuild (`local_shards`), so the repull asks again. Residual: junk planted before any manifest can still fail a CANDIDATE's rebuild (no pins to set it aside by). Tests: unit `a_squatters_pins_never_delete_held_copies`, `a_planted_shard_is_still_dropped_once_a_rebuild_proves_its_content`, `a_rebuild_deletes_the_copies_its_manifest_refutes`, harness `r4_planted_copies_give_way_to_the_answers_a_rebuild_proves`.

### Pending State in swarm.rs

- `pending_vault_downloads: HashMap<String, (String, usize, usize)>` — content_id -> (server_id, k, requested_count). Tracks in-progress downloads waiting for remote shards.
- `pending_shard_streams: HashMap<String, PendingShardStream>` — key `"{cid}:{si}"`. Registered when ShardStore/ShardResponse metadata arrives with empty data, indicating binary stream follows, or by a recovery plan. Contains server_id, content_id, shard_index, shard_key, k, m, total_size, tier, `sender` (the ONLY device whose stream completes it: the store's sender, the holder we asked, or the plan's source; never optional since session 32), `pledge`, `asked` (answers our pull: wrong bytes refute that holder), `recovery` (a planned transfer, never judged an unasked copy). The answer we asked for takes the slot over an unasked registration; while we pull a content id, an unasked copy lands only as the bytes the manifest pins (HOL-SEC-117 residuals).

---

## End-to-End Flow Examples

### Upload Flow (Erasure-Coded, 8-Member Server)

1. Dart sends `NodeCommand::VaultUploadFile` with pre-encrypted ciphertext + AES key/nonce.
2. `handle_vault_upload_file()` checks 8 members -> VaultMode::ErasureCoding { k:3, m:2 }.
3. `prepare_upload()` splits ciphertext into 3 data + 2 parity = 5 packed shards.
4. `place()` assigns each shard to a different member via XOR distance.
5. Local shards stored via ContentStore. Placements and manifest saved to DB.
6. For each remote shard: ShardStore metadata sent via MLS, shard bytes streamed via WS binary.
7. VaultManifestBroadcast sent to all members via MLS on the channel's relay ring.
8. Each receiver's `handle_envelope_vault_manifest_broadcast()` saves manifest locally.
9. Each shard receiver's `handle_envelope_shard_store()` registers pending_shard_stream, receives binary data, stores via ContentStore, sends ShardStoreAck.

### Download Flow (Erasure-Coded, Partial Local Shards)

1. Dart sends `NodeCommand::VaultDownloadFile`.
2. `handle_vault_download_file()` loads manifest, checks cache (miss).
3. Finds 1 local shard out of 5 (need k=3).
4. Loads/recomputes placements. Identifies 2 missing shards with online holders.
5. Sends ShardRequest to each holder via MLS.
6. Registers content_id in `pending_vault_downloads`.
7. Holders respond with ShardResponse metadata + binary stream.
8. As each shard arrives (via pending_shard_streams), stored locally.
9. When pending_vault_downloads reaches k=3 available shards, triggers reconstruction.
10. `reconstruct_file()` decodes erasure shards, decrypts AES, writes to vault_cache.
11. Emits `VaultDownloadComplete` with disk_path.

### Recovery Pool Flow

1. Initiator calls `handle_initiate_recovery_pool()`, joins `recovery:{server_id}:{token}` room.
2. Participants call `handle_join_recovery_pool()`, send RecoveryHello with shard inventories.
3. Pool coordinator (lowest DEVICE id) runs `vault_ops::coordinate_recovery` on every hello and welcome: `compute_transfer_plan()`, broadcast the plan FIRST (the member we stream to must hold it before our bytes), then apply its own part (the room never echoes a frame to its sender).
4. Members apply a plan only from the coordinator (`vault_ops::apply_recovery_plan`: content-id shape, send only to pool members); each planned shard stream completes only from the plan's `source_peer`.
5. When a member accumulates >= k shards for a file, reconstructs it locally.
6. Initiator or any member can call `handle_stop_recovery_pool()` to end session.
