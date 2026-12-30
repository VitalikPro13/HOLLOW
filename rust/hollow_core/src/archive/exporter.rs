use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::archive::types::*;
use crate::identity::native_identity::NativeKeypair;
use crate::storage::MessageStore;

// Row tuple shapes returned by the batch loaders in `MessageStore`.
type ReactionRows = HashMap<String, Vec<(String, String, i64, Option<String>, Option<String>)>>;
type EditRows = HashMap<String, Vec<(String, String, i64, Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>)>>;
type DeletionRows = HashMap<String, Vec<(String, i64, Option<String>, Option<String>)>>;
type RemovalRows = HashMap<String, Vec<(String, String, i64, Option<String>, Option<String>)>>;

/// Export a conversation as a `.hollow-archive` zip (returned as in-memory bytes), with
/// no check line.
#[cfg(test)]
pub(crate) fn export_archive(
    store: &MessageStore,
    keypair: &NativeKeypair,
    target: ArchiveTarget,
    file_mode: FileMode,
    data_dir: &Path,
) -> Result<Vec<u8>, String> {
    export_archive_checked(store, keypair, target, file_mode, data_dir, None)
}

/// [`export_archive`], stating each channel's check stamped on `device` (this device).
pub(crate) fn export_archive_checked(
    store: &MessageStore,
    keypair: &NativeKeypair,
    target: ArchiveTarget,
    file_mode: FileMode,
    data_dir: &Path,
    device: Option<&str>,
) -> Result<Vec<u8>, String> {
    let exporter_peer_id = keypair.peer_id();
    let export_timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    let (target_data, reactions_map, edits_map, deletions_map, removals_map) = read_consistently(store, SNAPSHOT_READS, || {
        let data = match &target {
            ArchiveTarget::Dm { peer_id } => dm_target_data(store, &exporter_peer_id, peer_id)?,
            ArchiveTarget::Channel {
                server_id,
                channel_id,
                channel_name,
            } => channel_target_data(store, server_id, channel_id, channel_name, device)?,
            ArchiveTarget::Server {
                server_id,
                server_name,
                channels,
            } => server_target_data(store, server_id, server_name, channels, device)?,
        };
        let message_ids: Vec<String> = data.messages.iter().map(|m| m.message_id.clone()).collect();
        Ok((
            data,
            store.load_reactions_for_sync(&message_ids)?,
            store.load_edits_for_messages(&message_ids)?,
            store.load_deletions_for_messages(&message_ids)?,
            store.load_reaction_removals_for_messages(&message_ids)?,
        ))
    })?;
    let TargetData {
        archive_type,
        peer_id: peer_id_opt,
        server_id: server_id_opt,
        channel_id: channel_id_opt,
        channel_name: channel_name_opt,
        server_name: server_name_opt,
        channels: channel_infos,
        messages,
        history: (history_from, history_reason),
        check,
    } = target_data;

    let mut messages = messages;
    attach_reactions(&mut messages, &reactions_map);

    let (all_edits, edits_by_mid) = build_edits(&edits_map);

    let (all_deletions, deletions_by_mid) = build_deletions(&deletions_map);

    let (all_removals, removals_by_mid) = build_removals(&removals_map);

    let pubkeys = collect_pubkeys(&messages, &all_edits, &all_deletions, &all_removals);

    let (file_metadata, file_bytes_map) = collect_files(store, data_dir, &messages, file_mode);

    let participants = collect_participants(&messages);

    let manifest = ArchiveManifest {
        format_version: ARCHIVE_WRITE_FORMAT,
        archive_type: archive_type.clone(),
        exporter_peer_id: exporter_peer_id.clone(),
        export_timestamp,
        message_count: messages.len() as u32,
        file_mode: file_mode.as_str().to_string(),
        peer_id: peer_id_opt,
        server_id: server_id_opt,
        channel_id: channel_id_opt,
        channel_name: channel_name_opt,
        server_name: server_name_opt,
        channels: channel_infos,
        participants,
        history_from,
        history_reason,
        history_checked_from: check.map(|c| c.0),
        history_checked_at: check.map(|c| c.1),
    };

    let manifest_json = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize manifest: {e}"))?;

    let mut message_jsons: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for msg in &messages {
        let json = serde_json::to_vec_pretty(msg)
            .map_err(|e| format!("Failed to serialize message {}: {e}", msg.message_id))?;
        message_jsons.insert(msg.message_id.clone(), json);
    }

    let edit_jsons = serialize_entries_by_mid(&edits_by_mid, "edits")?;
    let deletion_jsons = serialize_entries_by_mid(&deletions_by_mid, "deletions")?;
    let removal_jsons = serialize_entries_by_mid(&removals_by_mid, "reaction removals")?;

    let pubkeys_json = serde_json::to_vec_pretty(&pubkeys)
        .map_err(|e| format!("Failed to serialize pubkeys: {e}"))?;

    let mut file_meta_jsons: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for fm in &file_metadata {
        let json = serde_json::to_vec_pretty(fm)
            .map_err(|e| format!("Failed to serialize file metadata {}: {e}", fm.file_id))?;
        file_meta_jsons.insert(fm.file_id.clone(), json);
    }

    let file_hashes = build_file_hashes(&file_metadata);

    let content_hash = compute_archive_hash(
        &manifest_json,
        &message_jsons,
        &edit_jsons,
        &deletion_jsons,
        &removal_jsons,
        &file_hashes,
    );
    let content_hash_hex = hex::encode(content_hash);

    let signed = archive_signed_bytes(ARCHIVE_WRITE_FORMAT, &content_hash).ok_or("No signature form for the archive format")?;
    let sig = keypair.sign(&signed);
    let sig_b64 = base64::engine::general_purpose::STANDARD.encode(&sig);
    let pk_b64 = base64::engine::general_purpose::STANDARD.encode(keypair.public_key_protobuf());

    let archive_sig = ArchiveSignature {
        exporter_peer_id: exporter_peer_id.clone(),
        signature_b64: sig_b64,
        public_key_b64: pk_b64,
        content_hash_hex,
    };

    let archive_sig_json = serde_json::to_vec_pretty(&archive_sig)
        .map_err(|e| format!("Failed to serialize archive signature: {e}"))?;

    let mut zip_buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut zip_buf);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        zip_entry(&mut zip, "manifest.json", &manifest_json, options)?;

        for (mid, json) in &message_jsons {
            zip_entry(&mut zip, &format!("messages/{mid}.json"), json, options)?;
        }

        for (mid, json) in &edit_jsons {
            zip_entry(&mut zip, &format!("edits/{mid}.json"), json, options)?;
        }

        for (mid, json) in &deletion_jsons {
            zip_entry(&mut zip, &format!("deletions/{mid}.json"), json, options)?;
        }

        for (mid, json) in &removal_jsons {
            zip_entry(&mut zip, &format!("reaction_removals/{mid}.json"), json, options)?;
        }

        zip_entry(&mut zip, "pubkeys.json", &pubkeys_json, options)?;

        for (fid, json) in &file_meta_jsons {
            zip_entry(&mut zip, &format!("files/{fid}.meta.json"), json, options)?;
        }

        for (key, bytes) in &file_bytes_map {
            zip_entry(&mut zip, &format!("files/{key}"), bytes, options)?;
        }

        zip_entry(&mut zip, "archive_signature.json", &archive_sig_json, options)?;

        zip.finish().map_err(|e| format!("Failed to finalize zip: {e}"))?;
    }

    Ok(zip_buf.into_inner())
}

/// Per-target manifest fields + flattened message list (step 1 of export).
struct TargetData {
    archive_type: String,
    peer_id: Option<String>,
    server_id: Option<String>,
    channel_id: Option<String>,
    channel_name: Option<String>,
    server_name: Option<String>,
    channels: Vec<ArchiveChannelInfo>,
    messages: Vec<ArchiveMessage>,
    /// Channel archives: where this device's history began (`rows_and_history`).
    history: History,
    /// Channel archives: this device's check, (from, at).
    check: Option<(i64, i64)>,
}

/// A manifest's history statement: `history_from`, `history_reason`.
type History = (Option<i64>, Option<String>);
/// A channel's rows, its history statement and its check.
type ChannelRead = (Vec<crate::storage::messages::StoredChannelMessage>, History, Option<(i64, i64)>);

/// Load all DM messages with a peer (including hidden/deleted).
fn dm_target_data(
    store: &MessageStore,
    exporter_peer_id: &str,
    peer_id: &str,
) -> Result<TargetData, String> {
    let msgs = store.load_all_dm_messages(peer_id)?;
    let archive_msgs: Vec<ArchiveMessage> = msgs
        .into_iter()
        .map(|m| {
            let sender = if m.is_mine {
                exporter_peer_id.to_string()
            } else {
                m.peer_id.clone()
            };
            let mid = m.message_id.clone().unwrap_or_else(|| {
                format!("legacy-{}-{}", sender, m.timestamp)
            });
            ArchiveMessage {
                message_id: mid,
                sender_id: sender,
                text: m.text,
                timestamp: m.timestamp,
                signature: m.signature,
                public_key: m.public_key,
                edited_at: m.edited_at,
                hidden_at: m.hidden_at,
                reply_to_mid: m.reply_to_mid,
                file_id: m.file_id,
                channel_id: None,
                order_us: m.order_us,
                lp_digest: m.link_preview.as_ref()
                    .map(crate::node::crypto_handler::link_preview_digest),
                album_id: m.album_id,
                blob_pin: m.blob_pin,
                ext: m.ext,
                reactions: Vec::new(),
            }
        })
        .collect();
    Ok(TargetData {
        archive_type: "dm".to_string(),
        peer_id: Some(peer_id.to_string()),
        server_id: None,
        channel_id: None,
        channel_name: None,
        server_name: None,
        channels: Vec::new(),
        messages: archive_msgs,
        history: (None, None),
        check: None,
    })
}

/// Load all messages of a single channel (including hidden/deleted).
fn channel_target_data(
    store: &MessageStore,
    server_id: &str,
    channel_id: &str,
    channel_name: &Option<String>,
    device: Option<&str>,
) -> Result<TargetData, String> {
    let (msgs, history, check) = rows_and_history(store, server_id, channel_id, device)?;
    let archive_msgs: Vec<ArchiveMessage> = msgs
        .into_iter()
        .map(|m| {
            let mid = m.message_id.clone().unwrap_or_else(|| {
                format!("legacy-{}-{}", m.sender_id, m.timestamp)
            });
            ArchiveMessage {
                message_id: mid,
                sender_id: m.sender_id,
                text: m.text,
                timestamp: m.timestamp,
                signature: m.signature,
                public_key: m.public_key,
                edited_at: m.edited_at,
                hidden_at: m.hidden_at,
                reply_to_mid: m.reply_to_mid,
                file_id: m.file_id,
                channel_id: None,
                order_us: m.order_us,
                lp_digest: m.link_preview.as_ref()
                    .map(crate::node::crypto_handler::link_preview_digest),
                album_id: m.album_id,
                blob_pin: m.blob_pin,
                ext: m.ext,
                reactions: Vec::new(),
            }
        })
        .collect();
    Ok(TargetData {
        archive_type: "channel".to_string(),
        peer_id: None,
        server_id: Some(server_id.to_string()),
        channel_id: Some(channel_id.to_string()),
        channel_name: channel_name.clone(),
        server_name: None,
        channels: Vec::new(),
        messages: archive_msgs,
        history,
        check,
    })
}

/// Load all messages of every channel in a server (including hidden/deleted).
fn server_target_data(
    store: &MessageStore,
    server_id: &str,
    server_name: &str,
    channels: &[(String, String)],
    device: Option<&str>,
) -> Result<TargetData, String> {
    let mut archive_msgs: Vec<ArchiveMessage> = Vec::new();
    let mut channel_infos: Vec<ArchiveChannelInfo> = Vec::new();
    for (ch_id, ch_name) in channels {
        let (msgs, (history_from, history_reason), check) = rows_and_history(store, server_id, ch_id, device)?;
        let count = msgs.len() as u32;
        for m in msgs {
            let mid = m.message_id.clone().unwrap_or_else(|| {
                format!("legacy-{}-{}", m.sender_id, m.timestamp)
            });
            archive_msgs.push(ArchiveMessage {
                message_id: mid,
                sender_id: m.sender_id,
                text: m.text,
                timestamp: m.timestamp,
                signature: m.signature,
                public_key: m.public_key,
                edited_at: m.edited_at,
                hidden_at: m.hidden_at,
                reply_to_mid: m.reply_to_mid,
                file_id: m.file_id,
                channel_id: Some(ch_id.clone()),
                order_us: m.order_us,
                lp_digest: m.link_preview.as_ref()
                    .map(crate::node::crypto_handler::link_preview_digest),
                album_id: m.album_id,
                blob_pin: m.blob_pin,
                ext: m.ext,
                reactions: Vec::new(),
            });
        }
        channel_infos.push(ArchiveChannelInfo {
            channel_id: ch_id.clone(),
            channel_name: ch_name.clone(),
            message_count: count,
            history_from,
            history_reason,
            history_checked_from: check.map(|c| c.0),
            history_checked_at: check.map(|c| c.1),
        });
    }
    Ok(TargetData {
        archive_type: "server".to_string(),
        peer_id: None,
        server_id: Some(server_id.to_string()),
        channel_id: None,
        channel_name: None,
        server_name: Some(server_name.to_string()),
        channels: channel_infos,
        messages: archive_msgs,
        history: (None, None),
        check: None,
    })
}

/// Whether an export reads its rows and their history statements in one read transaction.
/// iOS keeps messages.db in a rollback journal, where that would hold a shared lock against
/// the node's writers (other connections) for the whole export; there `rows_and_history`
/// alone keeps the statement honest.
const SNAPSHOT_READS: bool = cfg!(not(target_os = "ios"));

/// Runs an export's reads, in one snapshot when `snapshot` is set: the node lands sync pages
/// and clears on its own connections meanwhile.
fn read_consistently<T>(store: &MessageStore, snapshot: bool, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if snapshot {
        store.in_read_snapshot(f)
    } else {
        f()
    }
}

/// A channel's rows and where this device's history of it began, for the manifest; no
/// statement when it knows of no gap at the start. The statement is read before and after
/// the rows and the less whole one kept, so a page or a clear landing in between never
/// makes it claim rows the archive does not carry. A read error fails the export. The
/// check (stamped on `device`) is read the same way and dropped when the reads differ.
fn rows_and_history(store: &MessageStore, server_id: &str, channel_id: &str, device: Option<&str>) -> Result<ChannelRead, String> {
    let check = |now: i64| device.and_then(|d| store.channel_history_check(server_id, channel_id, d, now));
    let now = crate::node::frame_auth::now_ms();
    let before = store.channel_history_coverage(server_id, channel_id)?;
    let check_before = check(now);
    between_reads("before");
    let rows = store.load_all_channel_messages(server_id, channel_id)?;
    between_reads("rows");
    let after = store.channel_history_coverage(server_id, channel_id)?;
    let check_after = check(now);
    let check = if check_before == check_after { check_after } else { None };
    let kept = if missing_at_start(&before) > missing_at_start(&after) { before } else { after };
    let history = match kept {
        Some(c) => (c.from, Some(c.reason.as_str().to_string())),
        None => (None, None),
    };
    Ok((rows, history, check))
}

/// How much of a channel a statement says is missing at the start: none (no statement),
/// up to its date, or everything (a mark holding nothing).
fn missing_at_start(c: &Option<crate::storage::messages::HistoryCoverage>) -> (u8, i64) {
    match c {
        None => (0, 0),
        Some(c) => (1, c.from.unwrap_or(i64::MAX)),
    }
}

/// Test hook between an export's reads, where another connection's commit can land.
#[cfg(test)]
type ReadHook = Box<dyn FnMut(&str)>;

#[cfg(test)]
thread_local! {
    static BETWEEN_READS: std::cell::RefCell<Option<ReadHook>> = const { std::cell::RefCell::new(None) };
}

fn between_reads(_stage: &str) {
    #[cfg(test)]
    BETWEEN_READS.with(|h| {
        if let Some(f) = h.borrow_mut().as_mut() {
            f(_stage)
        }
    });
}

/// Attach each message's reactions inline.
fn attach_reactions(messages: &mut [ArchiveMessage], reactions_map: &ReactionRows) {
    for msg in messages.iter_mut() {
        if let Some(rxns) = reactions_map.get(&msg.message_id) {
            msg.reactions = rxns
                .iter()
                .map(|(emoji, peer_id, added_at, sig, pk)| ArchiveReaction {
                    emoji: emoji.clone(),
                    peer_id: peer_id.clone(),
                    added_at: *added_at,
                    signature: sig.clone(),
                    public_key: pk.clone(),
                })
                .collect();
        }
    }
}

/// Build the flat + per-message edit lists.
fn build_edits(edits_map: &EditRows) -> (Vec<ArchiveEdit>, BTreeMap<String, Vec<ArchiveEdit>>) {
    let mut all_edits: Vec<ArchiveEdit> = Vec::new();
    let mut edits_by_mid: BTreeMap<String, Vec<ArchiveEdit>> = BTreeMap::new();
    for (mid, rows) in edits_map {
        let entries: Vec<ArchiveEdit> = rows
            .iter()
            .map(|(old_text, new_text, edited_at, sig, pk, prev_sig, prev_pk, prev_ts)| ArchiveEdit {
                message_id: mid.clone(),
                old_text: old_text.clone(),
                new_text: new_text.clone(),
                edited_at: *edited_at,
                signature: sig.clone(),
                public_key: pk.clone(),
                prev_signature: prev_sig.clone(),
                prev_public_key: prev_pk.clone(),
                prev_timestamp: *prev_ts,
            })
            .collect();
        all_edits.extend(entries.iter().cloned());
        edits_by_mid.insert(mid.clone(), entries);
    }
    (all_edits, edits_by_mid)
}

/// Build the flat + per-message deletion lists.
fn build_deletions(
    deletions_map: &DeletionRows,
) -> (Vec<ArchiveDeletion>, BTreeMap<String, Vec<ArchiveDeletion>>) {
    let mut all_deletions: Vec<ArchiveDeletion> = Vec::new();
    let mut deletions_by_mid: BTreeMap<String, Vec<ArchiveDeletion>> = BTreeMap::new();
    for (mid, rows) in deletions_map {
        let entries: Vec<ArchiveDeletion> = rows
            .iter()
            .map(|(deleted_text, deleted_at, sig, pk)| ArchiveDeletion {
                message_id: mid.clone(),
                deleted_text: deleted_text.clone(),
                deleted_at: *deleted_at,
                signature: sig.clone(),
                public_key: pk.clone(),
            })
            .collect();
        all_deletions.extend(entries.iter().cloned());
        deletions_by_mid.insert(mid.clone(), entries);
    }
    (all_deletions, deletions_by_mid)
}

/// Build the flat + per-message reaction-removal lists.
fn build_removals(
    removals_map: &RemovalRows,
) -> (Vec<ArchiveReactionRemoval>, BTreeMap<String, Vec<ArchiveReactionRemoval>>) {
    let mut all_removals: Vec<ArchiveReactionRemoval> = Vec::new();
    let mut removals_by_mid: BTreeMap<String, Vec<ArchiveReactionRemoval>> = BTreeMap::new();
    for (mid, rows) in removals_map {
        let entries: Vec<ArchiveReactionRemoval> = rows
            .iter()
            .map(|(emoji, peer_id, removed_at, sig, pk)| ArchiveReactionRemoval {
                message_id: mid.clone(),
                emoji: emoji.clone(),
                peer_id: peer_id.clone(),
                removed_at: *removed_at,
                signature: sig.clone(),
                public_key: pk.clone(),
            })
            .collect();
        all_removals.extend(entries.iter().cloned());
        removals_by_mid.insert(mid.clone(), entries);
    }
    (all_removals, removals_by_mid)
}

/// Collect unique public keys from messages and their reactions.
fn collect_message_pubkeys(messages: &[ArchiveMessage], pubkey_map: &mut HashMap<String, String>) {
    for msg in messages {
        if let Some(pk) = &msg.public_key {
            // Derive peer_id from the public key to verify it matches sender_id.
            pubkey_map.entry(msg.sender_id.clone()).or_insert_with(|| pk.clone());
        }
        for rxn in &msg.reactions {
            if let Some(pk) = &rxn.public_key {
                pubkey_map.entry(rxn.peer_id.clone()).or_insert_with(|| pk.clone());
            }
        }
    }
}

/// Collect unique public keys across all archive entry kinds.
fn collect_pubkeys(
    messages: &[ArchiveMessage],
    all_edits: &[ArchiveEdit],
    all_deletions: &[ArchiveDeletion],
    all_removals: &[ArchiveReactionRemoval],
) -> Vec<ArchivePubKey> {
    let mut pubkey_map: HashMap<String, String> = HashMap::new(); // peer_id -> pk_b64
    collect_message_pubkeys(messages, &mut pubkey_map);
    for edit in all_edits {
        if let (Some(pk), Some(msg)) = (
            &edit.public_key,
            messages.iter().find(|m| m.message_id == edit.message_id),
        ) {
            pubkey_map.entry(msg.sender_id.clone()).or_insert_with(|| pk.clone());
        }
    }
    for del in all_deletions {
        if let (Some(pk), Some(msg)) = (
            &del.public_key,
            messages.iter().find(|m| m.message_id == del.message_id),
        ) {
            pubkey_map.entry(msg.sender_id.clone()).or_insert_with(|| pk.clone());
        }
    }
    for rem in all_removals {
        if let Some(pk) = &rem.public_key {
            pubkey_map.entry(rem.peer_id.clone()).or_insert_with(|| pk.clone());
        }
    }

    pubkey_map
        .iter()
        .map(|(pid, pk)| ArchivePubKey {
            peer_id: pid.clone(),
            public_key_b64: pk.clone(),
        })
        .collect()
}

/// Gather file metadata and (mode permitting) file bytes for the zip.
fn collect_files(
    store: &MessageStore,
    data_dir: &Path,
    messages: &[ArchiveMessage],
    file_mode: FileMode,
) -> (Vec<ArchiveFileMetadata>, BTreeMap<String, Vec<u8>>) {
    let files_dir = data_dir.join("files");
    let mut file_metadata: Vec<ArchiveFileMetadata> = Vec::new();
    let mut file_bytes_map: BTreeMap<String, Vec<u8>> = BTreeMap::new(); // file_id.ext -> bytes

    let file_ids: HashSet<String> = messages
        .iter()
        .filter_map(|m| m.file_id.clone())
        .collect();

    for fid in &file_ids {
        if let Ok(Some(sf)) = store.get_file_metadata(fid) {
            let should_include = match file_mode {
                FileMode::Full => true,
                FileMode::ImagesOnly => sf.is_image,
                FileMode::Placeholder => false,
            };

            let file_path = files_dir.join(format!("{}.{}", sf.file_id, sf.file_ext));
            let (sha256, included) = if should_include && file_path.exists() {
                read_file_for_archive(&file_path, &sf.file_id, &sf.file_ext, &mut file_bytes_map)
            } else {
                (None, false)
            };

            file_metadata.push(ArchiveFileMetadata {
                file_id: sf.file_id,
                file_name: sf.file_name,
                file_ext: sf.file_ext,
                mime_type: sf.mime_type,
                size_bytes: sf.size_bytes,
                is_image: sf.is_image,
                width: sf.width,
                height: sf.height,
                sha256,
                included,
            });
        }
    }

    (file_metadata, file_bytes_map)
}

/// Read file bytes from disk, hash them, and stash them for the zip.
/// Returns `(sha256_hex, included)`. A file over the send limit (a storage node carried
/// it) stays a card without bytes: the export and the viewer both hold the zip in memory.
fn read_file_for_archive(
    file_path: &Path,
    file_id: &str,
    file_ext: &str,
    file_bytes_map: &mut BTreeMap<String, Vec<u8>>,
) -> (Option<String>, bool) {
    let limit = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE;
    if crate::node::at_rest::plaintext_len(file_path).is_ok_and(|len| len > limit) {
        return (None, false);
    }
    // The archive carries PLAINTEXT attachments and hashes them, so the at-rest
    // layer has to come off on the way out.
    match crate::node::at_rest::read_all(file_path) {
        Ok(bytes) => {
            let hash = Sha256::digest(&bytes);
            let hash_hex = hex::encode(hash);
            let key = format!("{}.{}", file_id, file_ext);
            file_bytes_map.insert(key, bytes);
            (Some(hash_hex), true)
        }
        Err(_) => (None, false),
    }
}

/// Build the sorted participant list.
fn collect_participants(messages: &[ArchiveMessage]) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    for msg in messages {
        set.insert(msg.sender_id.clone());
    }
    let mut v: Vec<String> = set.into_iter().collect();
    v.sort();
    v
}

/// Serialize per-message entry lists to pretty JSON, keyed by message id.
fn serialize_entries_by_mid<T: serde::Serialize>(
    by_mid: &BTreeMap<String, Vec<T>>,
    kind: &str,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut jsons: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (mid, entries) in by_mid {
        let json = serde_json::to_vec_pretty(entries)
            .map_err(|e| format!("Failed to serialize {kind} for {mid}: {e}"))?;
        jsons.insert(mid.clone(), json);
    }
    Ok(jsons)
}

/// Map file_id → sha256 (or "placeholder") for the archive hash.
fn build_file_hashes(file_metadata: &[ArchiveFileMetadata]) -> BTreeMap<String, String> {
    let mut file_hashes: BTreeMap<String, String> = BTreeMap::new();
    for fm in file_metadata {
        let hash = if let Some(h) = &fm.sha256 {
            h.clone()
        } else {
            "placeholder".to_string()
        };
        file_hashes.insert(fm.file_id.clone(), hash);
    }
    file_hashes
}

/// Write one file entry into the zip.
fn zip_entry<W: Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    name: &str,
    bytes: &[u8],
    options: zip::write::SimpleFileOptions,
) -> Result<(), String> {
    zip.start_file(name, options)
        .map_err(|e| format!("Zip error: {e}"))?;
    zip.write_all(bytes)
        .map_err(|e| format!("Zip write error: {e}"))
}

/// Compute a deterministic SHA-256 hash over the entire archive content.
///
/// The hash covers: manifest + sorted message JSONs + sorted edit JSONs +
/// sorted deletion JSONs + sorted removal JSONs + sorted file hashes.
/// Using BTreeMap guarantees sorted iteration order for determinism.
fn compute_archive_hash(
    manifest_json: &[u8],
    message_jsons: &BTreeMap<String, Vec<u8>>,
    edit_jsons: &BTreeMap<String, Vec<u8>>,
    deletion_jsons: &BTreeMap<String, Vec<u8>>,
    removal_jsons: &BTreeMap<String, Vec<u8>>,
    file_hashes: &BTreeMap<String, String>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();

    // Manifest
    hasher.update(manifest_json);
    hasher.update(b"\n");

    // Messages (sorted by message_id via BTreeMap)
    for json in message_jsons.values() {
        let h = Sha256::digest(json);
        hasher.update(hex::encode(h).as_bytes());
        hasher.update(b"\n");
    }

    // Edits
    for json in edit_jsons.values() {
        let h = Sha256::digest(json);
        hasher.update(hex::encode(h).as_bytes());
        hasher.update(b"\n");
    }

    // Deletions
    for json in deletion_jsons.values() {
        let h = Sha256::digest(json);
        hasher.update(hex::encode(h).as_bytes());
        hasher.update(b"\n");
    }

    // Reaction removals
    for json in removal_jsons.values() {
        let h = Sha256::digest(json);
        hasher.update(hex::encode(h).as_bytes());
        hasher.update(b"\n");
    }

    // File hashes
    for hash in file_hashes.values() {
        hasher.update(hash.as_bytes());
        hasher.update(b"\n");
    }

    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.14 writes format 2 (the `hollow-archive1` tagged signature) and what it writes
    /// opens with a valid signature; format 1 archives keep opening (loader tests).
    #[test]
    fn w2c_an_export_is_format_2_and_verifies() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = MessageStore::open(tmp.path().join("messages.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let keypair = NativeKeypair::from_secret_bytes(&[7; 32]);
        let target = ArchiveTarget::Channel { server_id: "srv".into(), channel_id: "ch".into(), channel_name: Some("general".into()) };
        let bytes = export_archive(&store, &keypair, target, FileMode::Placeholder, tmp.path()).unwrap();
        let loaded = crate::archive::loader::load_archive(&bytes).unwrap();
        assert_eq!(loaded.manifest.format_version, 2, "the export still writes format 1");
        assert!(loaded.archive_signature_valid, "a format 2 export does not verify");
    }

    /// A storage node's file can be gigabytes, and the whole zip sits in memory here and
    /// in the viewer: past the send limit an archive keeps the file's card alone.
    #[test]
    fn a_file_over_the_send_limit_stays_a_card_in_an_archive() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let limit = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE;
        let sized = |name: &str, len: u64| {
            let path = tmp.path().join(name);
            std::fs::File::create(&path).unwrap().set_len(len).unwrap();
            path
        };
        let mut zipped = BTreeMap::new();
        assert_eq!(read_file_for_archive(&sized("big.mp4", limit + 1), "big", "mp4", &mut zipped), (None, false));
        assert!(zipped.is_empty(), "the bytes went into the archive");
        let (hash, included) = read_file_for_archive(&sized("at.mp4", limit), "at", "mp4", &mut zipped);
        assert!(hash.is_some() && included, "a file at the limit is left out");
        assert_eq!(zipped["at.mp4"].len() as u64, limit);
    }
}

// t6-archive-honesty
#[cfg(test)]
mod t6_archive_history {
    use super::*;
    use serde::Serialize;
    use std::io::{Read, Write};

    const T: i64 = 1_700_000_000_000;

    /// The manifest as every build before T6 wrote it, field for field: what an older
    /// loader parses and what a whole channel's export must still write byte for byte.
    #[derive(Serialize, serde::Deserialize)]
    struct PreT6Manifest {
        format_version: u32,
        archive_type: String,
        exporter_peer_id: String,
        export_timestamp: i64,
        message_count: u32,
        file_mode: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        server_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        channel_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_name: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        channels: Vec<PreT6ChannelInfo>,
        participants: Vec<String>,
    }

    #[derive(Serialize, serde::Deserialize)]
    struct PreT6ChannelInfo {
        channel_id: String,
        channel_name: String,
        message_count: u32,
    }

    fn store(tmp: &Path) -> MessageStore {
        MessageStore::open(tmp.join("messages.db").to_str().unwrap(), &"ab".repeat(32)).unwrap()
    }

    fn post(store: &MessageStore, ch: &str, mid: &str, ts: i64) {
        store
            .insert_channel_message("srv", ch, "alice", mid, false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
    }

    /// "cleared": history cleared, then a post; "late": a late join's hole; "whole": all.
    fn seeded(tmp: &Path) -> MessageStore {
        let s = store(tmp);
        post(&s, "cleared", "c0", T);
        s.clear_history_in(Some("srv"), &[("srv".into(), "cleared".into())], T + 1_000).unwrap();
        post(&s, "cleared", "c1", T + 60_000);
        s.open_top_holes("srv", &["late".into()], T + 5_000, T + 5_000).unwrap();
        post(&s, "late", "l1", T + 6_000);
        post(&s, "whole", "w1", T);
        s
    }

    fn channel(ch: &str) -> ArchiveTarget {
        ArchiveTarget::Channel { server_id: "srv".into(), channel_id: ch.into(), channel_name: Some(ch.into()) }
    }

    fn server() -> ArchiveTarget {
        let channels = ["cleared", "late", "whole"].iter().map(|c| (c.to_string(), c.to_string())).collect();
        ArchiveTarget::Server { server_id: "srv".into(), server_name: "Srv".into(), channels }
    }

    fn export(s: &MessageStore, tmp: &Path, target: ArchiveTarget) -> Vec<u8> {
        export_archive(s, &NativeKeypair::from_secret_bytes(&[7; 32]), target, FileMode::Placeholder, tmp).unwrap()
    }

    fn entries(zip_bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).unwrap();
        (0..z.len())
            .map(|i| {
                let mut f = z.by_index(i).unwrap();
                let mut buf = Vec::new();
                f.read_to_end(&mut buf).unwrap();
                (f.name().unwrap().into_owned(), buf)
            })
            .collect()
    }

    fn manifest_bytes(zip_bytes: &[u8]) -> Vec<u8> {
        entries(zip_bytes).into_iter().find(|(n, _)| n == "manifest.json").unwrap().1
    }

    fn with_manifest(zip_bytes: &[u8], manifest: &[u8]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut out);
        for (name, bytes) in entries(zip_bytes) {
            z.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(if name == "manifest.json" { manifest } else { &bytes }).unwrap();
        }
        z.finish().unwrap();
        out.into_inner()
    }

    fn statement(from: Option<i64>, reason: Option<&str>) -> (Option<i64>, Option<String>) {
        (from, reason.map(str::to_string))
    }

    /// A channel archive from a device lacking the channel's start says where its history
    /// began and why; a server archive says it per channel; a whole channel says nothing.
    /// The statement is signed: the archive still verifies.
    #[test]
    fn t6_manifest_states_where_history_begins() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let s = seeded(tmp.path());
        for (ch, want) in [
            ("cleared", statement(Some(T + 60_000), Some("cleared"))),
            ("late", statement(Some(T + 6_000), Some("joined_later"))),
            ("whole", statement(None, None)),
        ] {
            let loaded = crate::archive::loader::load_archive(&export(&s, tmp.path(), channel(ch))).unwrap();
            assert!(loaded.archive_signature_valid, "{ch}: the archive does not verify");
            assert_eq!((loaded.manifest.history_from, loaded.manifest.history_reason.clone()), want, "{ch}");
        }
        let loaded = crate::archive::loader::load_archive(&export(&s, tmp.path(), server())).unwrap();
        assert!(loaded.archive_signature_valid);
        assert_eq!((loaded.manifest.history_from, loaded.manifest.history_reason.clone()), (None, None), "a server archive states it per channel");
        let per: Vec<_> = loaded.manifest.channels.iter().map(|c| (c.channel_id.as_str(), c.history_from, c.history_reason.as_deref())).collect();
        assert_eq!(per, vec![("cleared", Some(T + 60_000), Some("cleared")), ("late", Some(T + 6_000), Some("joined_later")), ("whole", None, None)]);
        let dm = crate::archive::loader::load_archive(&export(&s, tmp.path(), ArchiveTarget::Dm { peer_id: "bob".into() })).unwrap();
        assert_eq!((dm.manifest.history_from, dm.manifest.history_reason), (None, None), "a DM archive states nothing");
    }

    /// A whole channel's export writes manifest.json byte for byte as the code before T6
    /// did for the same input, so archives from either open alike everywhere, and it opens
    /// and verifies stating nothing.
    #[test]
    fn t6_a_whole_history_manifest_keeps_its_pre_t6_bytes() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let s = store(tmp.path());
        post(&s, "whole", "w1", T);
        post(&s, "other", "o1", T);
        for target in [channel("whole"), ArchiveTarget::Server { server_id: "srv".into(), server_name: "Srv".into(), channels: vec![("whole".into(), "whole".into()), ("other".into(), "other".into())] }] {
            let zip = export(&s, tmp.path(), target);
            let bytes = manifest_bytes(&zip);
            let old: PreT6Manifest = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(serde_json::to_vec_pretty(&old).unwrap(), bytes, "a whole export's manifest is not the pre-T6 bytes");
            let loaded = crate::archive::loader::load_archive(&zip).unwrap();
            assert!(loaded.archive_signature_valid);
            assert!(loaded.manifest.history_from.is_none() && loaded.manifest.channels.iter().all(|c| c.history_reason.is_none()));
        }
    }

    /// An archive stating where history began opens in a loader that does not know the
    /// fields (parsed by the pre-T6 shape, which ignores them, over the same signed raw
    /// bytes), and stripping or changing the statement breaks the archive signature.
    #[test]
    fn t6_the_statement_is_signed_and_older_loaders_ignore_it() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let s = seeded(tmp.path());
        for target in [channel("cleared"), server()] {
            let zip = export(&s, tmp.path(), target);
            let bytes = manifest_bytes(&zip);
            let old: PreT6Manifest = serde_json::from_slice(&bytes).expect("an older loader refused the manifest");
            assert_eq!(old.format_version, ARCHIVE_WRITE_FORMAT);
            assert!(crate::archive::loader::load_archive(&zip).unwrap().archive_signature_valid);

            let stripped = with_manifest(&zip, &serde_json::to_vec_pretty(&old).unwrap());
            assert!(!crate::archive::loader::load_archive(&stripped).unwrap().archive_signature_valid, "the statement was dropped unnoticed");
            let text = String::from_utf8(bytes).unwrap();
            let moved = text.replacen(&format!("{}", T + 60_000), &format!("{}", T - 1), 1);
            assert_ne!(moved, text);
            let changed = with_manifest(&zip, moved.as_bytes());
            assert!(!crate::archive::loader::load_archive(&changed).unwrap().archive_signature_valid, "a moved start went unnoticed");
        }
    }

    /// The history statement in someone else's archive reaches Dart only shaped, in both
    /// FFI reads and per channel: a known reason or "other", a date only within the range
    /// Dart can show.
    #[test]
    fn t6_a_history_statement_reaches_dart_only_shaped() {
        let other = Some(OTHER_HISTORY_REASON.to_string());
        let shown = |from, reason| shown_history(from, reason, T);
        assert_eq!(shown(None, None), (None, None));
        assert_eq!(shown(Some(T), Some("cleared")), (Some(T), Some("cleared".into())));
        assert_eq!(shown(Some(T), Some("joined_later")), (Some(T), Some("joined_later".into())));
        assert_eq!(shown(Some(T), Some("window")), (Some(T), Some("window".into())));
        assert_eq!(shown(Some(T), Some("Cleared\u{202e}")), (Some(T), other.clone()));
        assert_eq!(shown(Some(T), None), (Some(T), other.clone()), "a date with no reason still says history began later");
        assert_eq!(shown(None, Some("")), (None, other.clone()));
        for bad in [0, -1, i64::MIN + 1, i64::MAX, 8_640_000_000_000_001] {
            assert_eq!(shown_history(Some(bad), Some("cleared"), i64::MAX), (None, Some("cleared".into())), "{bad} reached Dart");
        }
        assert_eq!(shown_history(Some(8_640_000_000_000_000), Some("cleared"), i64::MAX).0, Some(8_640_000_000_000_000));

        let tmp = crate::test_tmp::tempdir().unwrap();
        let manifest = serde_json::to_vec(&serde_json::json!({
            "format_version": 2, "archive_type": "server", "exporter_peer_id": "", "export_timestamp": T,
            "message_count": 0, "file_mode": "placeholder", "participants": [],
            "history_from": -5, "history_reason": "<b>trust me</b>",
            "channels": [
                {"channel_id": "a", "channel_name": "a", "message_count": 0, "history_from": i64::MAX, "history_reason": "joined_later"},
                {"channel_id": "b", "channel_name": "b", "message_count": 0, "history_from": T, "history_reason": "x".repeat(4096)},
                {"channel_id": "c", "channel_name": "c", "message_count": 0},
            ],
        }))
        .unwrap();
        let path = tmp.path().join("x.hollow-archive");
        let mut out = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut out);
        z.start_file("manifest.json", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(&manifest).unwrap();
        z.finish().unwrap();
        std::fs::write(&path, out.into_inner()).unwrap();
        let path = path.to_string_lossy().into_owned();

        let verified = crate::api::archive::verify_archive(path.clone()).unwrap();
        let loaded = crate::api::archive::load_archive(path).unwrap();
        for (v, which) in [(&verified, "verify"), (&loaded.verification, "load")] {
            assert_eq!((v.history_from, v.history_reason.clone()), (None, other.clone()), "{which}: top level");
            let per: Vec<_> = v.channels.iter().map(|c| (c.history_from, c.history_reason.clone())).collect();
            assert_eq!(per, vec![(None, Some("joined_later".into())), (Some(T), other.clone()), (None, None)], "{which}: per channel");
        }
        let per: Vec<_> = loaded.channels.iter().map(|c| (c.history_from, c.history_reason.clone())).collect();
        assert_eq!(per[1], (Some(T), other), "load: the viewer's channel list");
    }

    /// A date no archive can honestly state, later than a day past its own export, is
    /// dropped and the reason kept.
    #[test]
    fn t6_a_date_past_the_export_is_dropped() {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        assert_eq!(shown_history(Some(T + DAY), Some("cleared"), T), (Some(T + DAY), Some("cleared".into())), "a clock a little ahead");
        assert_eq!(shown_history(Some(T + DAY + 1), Some("cleared"), T), (None, Some("cleared".into())));
        assert_eq!(shown_history(Some(8_000_000_000_000_000), Some("joined_later"), T), (None, Some("joined_later".into())), "Sep 13, 275760");
        assert_eq!(shown_history(Some(T), Some("cleared"), i64::MIN), (None, Some("cleared".into())), "a date after a nonsense export time");
    }

    /// A statement field this build cannot read (a float, a number past i64, a reason that
    /// is not a string) opens as "other" with no date, never refusing the archive and never
    /// reading as no statement; the archive still verifies, as its raw bytes are signed.
    #[test]
    fn t6_a_malformed_statement_opens_as_other() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let s = store(tmp.path());
        let keypair = NativeKeypair::from_secret_bytes(&[7; 32]);
        let target = ArchiveTarget::Server {
            server_id: "srv".into(),
            server_name: "Srv".into(),
            channels: ["a", "b", "c", "d"].iter().map(|c| (c.to_string(), c.to_string())).collect(),
        };
        let zip = export_archive(&s, &keypair, target, FileMode::Placeholder, tmp.path()).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes(&zip)).unwrap();
        manifest["export_timestamp"] = serde_json::json!(T);
        manifest["history_from"] = serde_json::json!(1.5e20);
        manifest["history_reason"] = serde_json::json!(7);
        let channels = manifest["channels"].as_array_mut().unwrap();
        channels[0]["history_from"] = serde_json::json!("soon");
        channels[0]["history_reason"] = serde_json::json!("cleared");
        channels[1]["history_from"] = serde_json::json!(T);
        channels[1]["history_reason"] = serde_json::json!(["cleared"]);
        channels[2]["history_from"] = serde_json::json!(u64::MAX);
        channels[3]["history_from"] = serde_json::Value::Null;
        channels[3]["history_reason"] = serde_json::Value::Null;
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap();

        // Signed as an exporter would sign these exact bytes.
        let empty = BTreeMap::new();
        let hash = compute_archive_hash(&manifest, &empty, &empty, &empty, &empty, &BTreeMap::new());
        let signed = archive_signed_bytes(ARCHIVE_WRITE_FORMAT, &hash).unwrap();
        let sig = ArchiveSignature {
            exporter_peer_id: keypair.peer_id(),
            signature_b64: base64::engine::general_purpose::STANDARD.encode(keypair.sign(&signed)),
            public_key_b64: base64::engine::general_purpose::STANDARD.encode(keypair.public_key_protobuf()),
            content_hash_hex: hex::encode(hash),
        };
        let resigned = with_entries(&zip, &[("manifest.json", manifest), ("archive_signature.json", serde_json::to_vec_pretty(&sig).unwrap())]);
        let path = tmp.path().join("malformed.hollow-archive");
        std::fs::write(&path, resigned).unwrap();
        let path = path.to_string_lossy().into_owned();

        let other = (None, Some(OTHER_HISTORY_REASON.to_string()));
        let verified = crate::api::archive::verify_archive(path.clone()).expect("a malformed statement refused the archive");
        let loaded = crate::api::archive::load_archive(path).expect("a malformed statement refused the archive");
        for (v, which) in [(&verified, "verify"), (&loaded.verification, "load")] {
            assert!(v.archive_signature_valid, "{which}: the archive no longer verifies");
            assert_eq!((v.history_from, v.history_reason.clone()), other, "{which}: top level");
            let per: Vec<_> = v.channels.iter().map(|c| (c.history_from, c.history_reason.clone())).collect();
            assert_eq!(per, vec![other.clone(), other.clone(), other.clone(), (None, None)], "{which}: per channel");
        }
    }

    fn with_entries(zip_bytes: &[u8], replaced: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(&mut out);
        for (name, bytes) in entries(zip_bytes) {
            let bytes = replaced.iter().find(|(n, _)| *n == name).map_or(bytes, |(_, b)| b.clone());
            z.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(&bytes).unwrap();
        }
        z.finish().unwrap();
        out.into_inner()
    }

    fn store_at(path: &Path) -> MessageStore {
        MessageStore::open(path.to_str().unwrap(), &"ab".repeat(32)).unwrap()
    }

    /// Runs `f` at every point between an export's reads on this thread.
    fn between_reads_run(f: impl FnMut(&str) + 'static) {
        BETWEEN_READS.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    fn no_between_reads() {
        BETWEEN_READS.with(|h| *h.borrow_mut() = None);
    }

    /// A late joiner's channel: a hole taken from the top at `T + 5_000` and one row there.
    fn late_joiner(path: &Path) -> MessageStore {
        let s = store_at(path);
        s.open_top_holes("srv", &["ch".into()], T + 5_000, T + 5_000).unwrap();
        post(&s, "ch", "l1", T + 6_000);
        s
    }

    /// The hole's last page, landed by another connection: older rows, the hole closed.
    fn fill_the_hole(other: &MessageStore) {
        post(other, "ch", "l0", T + 1_000);
        other.note_top_page("srv", "ch", true, false, Some((T + 1_000, "l0"))).unwrap();
        other.close_channel_hole("srv", "ch").unwrap();
    }

    /// An hour: wider than the skew a clear's floor allows for.
    const H: i64 = 60 * 60 * 1000;

    /// A channel held whole: rows at `T` and `T + 2H`.
    fn held_whole(path: &Path) -> MessageStore {
        let s = store_at(path);
        post(&s, "ch", "r1", T);
        post(&s, "ch", "r2", T + 2 * H);
        s
    }

    /// A clear at `T + 3H` by another connection: every row held goes.
    fn clear_ch(other: &MessageStore) {
        other.clear_history_in(Some("srv"), &[("srv".into(), "ch".into())], T + 3 * H).unwrap();
    }

    fn ids(archive: &LoadedArchive) -> Vec<String> {
        let mut ids: Vec<_> = archive.messages.iter().map(|m| m.message_id.clone()).collect();
        ids.sort();
        ids
    }

    /// The statement and the rows an archive carries come from one state of the database: a
    /// hole page landing between the row read and the statement read never makes the
    /// archive claim rows it does not carry (closing the hole once read as "whole"), and a
    /// clear before the rows plus a late row after them never names a start the archive
    /// lacks.
    #[test]
    fn t6_the_statement_and_the_rows_come_from_one_snapshot() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let single = || ArchiveTarget::Channel { server_id: "srv".into(), channel_id: "ch".into(), channel_name: None };
        let whole_server = || ArchiveTarget::Server { server_id: "srv".into(), server_name: "Srv".into(), channels: vec![("ch".into(), "ch".into())] };
        let statement_of = |a: &LoadedArchive| match a.manifest.archive_type.as_str() {
            "server" => (a.manifest.channels[0].history_from, a.manifest.channels[0].history_reason.clone()),
            _ => (a.manifest.history_from, a.manifest.history_reason.clone()),
        };

        for (i, target) in [single(), whole_server()].into_iter().enumerate() {
            let path = tmp.path().join(format!("late{i}.db"));
            let s = late_joiner(&path);
            let other = store_at(&path);
            between_reads_run(move |stage| if stage == "rows" { fill_the_hole(&other) });
            let archive = crate::archive::loader::load_archive(&export(&s, tmp.path(), target)).unwrap();
            no_between_reads();
            assert_eq!(ids(&archive), vec!["l1"], "a page landing after the rows reached the archive");
            assert_eq!(statement_of(&archive), statement(Some(T + 6_000), Some("joined_later")), "the archive claimed rows it does not carry");
        }

        for (i, target) in [single(), whole_server()].into_iter().enumerate() {
            let path = tmp.path().join(format!("whole{i}.db"));
            let s = held_whole(&path);
            let other = store_at(&path);
            between_reads_run(move |stage| match stage {
                "before" => clear_ch(&other),
                _ => post(&other, "ch", "r3", T + 4 * H),
            });
            let archive = crate::archive::loader::load_archive(&export(&s, tmp.path(), target)).unwrap();
            no_between_reads();
            // The start a statement names is a row the device held, so the archive carries it.
            let (from, _) = statement_of(&archive);
            assert!(
                from.is_none_or(|from| archive.messages.iter().any(|m| m.timestamp == from)),
                "the archive names a start ({from:?}) it does not carry"
            );
            assert_eq!(ids(&archive), vec!["r1", "r2"], "the rows are not one state of the database");
            assert_eq!(statement_of(&archive), statement(None, None));
        }
    }

    /// Where an export cannot hold one snapshot (iOS), the statement is read before and
    /// after the rows and the less whole one kept: a hole closing after the rows were read
    /// keeps the earlier start, and a clear landing before them is stated.
    #[test]
    fn t6_without_a_snapshot_the_statement_is_read_around_the_rows() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("late.db");
        let s = late_joiner(&path);
        let other = store_at(&path);
        between_reads_run(move |stage| if stage == "rows" { fill_the_hole(&other) });
        let (rows, history, _) = read_consistently(&s, false, || rows_and_history(&s, "srv", "ch", None)).unwrap();
        no_between_reads();
        assert_eq!(rows.len(), 1);
        assert_eq!(history, statement(Some(T + 6_000), Some("joined_later")), "a hole closing after the rows read as whole");

        let path = tmp.path().join("whole.db");
        let s = held_whole(&path);
        let other = store_at(&path);
        between_reads_run(move |stage| if stage == "before" { clear_ch(&other) });
        let (rows, history, _) = read_consistently(&s, false, || rows_and_history(&s, "srv", "ch", None)).unwrap();
        no_between_reads();
        assert!(rows.is_empty());
        assert_eq!(history, statement(None, Some("cleared")), "a clear before the rows went unstated");
    }

    /// A coverage read that fails fails the export: it never signs a reason it does not know.
    #[test]
    fn t6_an_unreadable_statement_fails_the_export() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let s = store(tmp.path());
        post(&s, "ch", "m1", T);
        s.conn_for_test().execute_batch("DROP TABLE channel_sync_holes").unwrap();
        let target = ArchiveTarget::Channel { server_id: "srv".into(), channel_id: "ch".into(), channel_name: None };
        assert!(export_archive(&s, &NativeKeypair::from_secret_bytes(&[7; 32]), target, FileMode::Placeholder, tmp.path()).is_err());
        let target = ArchiveTarget::Server { server_id: "srv".into(), server_name: "Srv".into(), channels: vec![("ch".into(), "ch".into())] };
        assert!(export_archive(&s, &NativeKeypair::from_secret_bytes(&[7; 32]), target, FileMode::Placeholder, tmp.path()).is_err());
    }

    fn export_on(s: &MessageStore, tmp: &Path, target: ArchiveTarget, device: &str) -> LoadedArchive {
        let zip = export_archive_checked(s, &NativeKeypair::from_secret_bytes(&[7; 32]), target, FileMode::Placeholder, tmp, Some(device)).unwrap();
        crate::archive::loader::load_archive(&zip).unwrap()
    }

    /// The check line rides the signed manifest only with a check stamped on THIS device;
    /// a channel without one, or one stamped on another device, states none.
    #[test]
    fn manifest_carries_the_check_only_with_a_record() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let s = store(tmp.path());
        let now = crate::node::frame_auth::now_ms();
        post(&s, "ch", "m1", now - 60_000);
        post(&s, "other", "m2", now - 60_000);
        s.note_channel_check("srv", "ch", now - 120_000, now - 1_000, "w", "dev-a").unwrap();
        let single = |ch: &str| ArchiveTarget::Channel { server_id: "srv".into(), channel_id: ch.into(), channel_name: None };
        let a = export_on(&s, tmp.path(), single("ch"), "dev-a");
        assert!(a.archive_signature_valid);
        assert_eq!((a.manifest.history_checked_from, a.manifest.history_checked_at), (Some(now - 120_000), Some(now - 1_000)));
        let b = export_on(&s, tmp.path(), single("ch"), "dev-b");
        assert_eq!((b.manifest.history_checked_from, b.manifest.history_checked_at), (None, None), "another device's check was stated");
        let c = export_on(&s, tmp.path(), single("other"), "dev-a");
        assert_eq!(c.manifest.history_checked_at, None, "a channel without a check stated one");
        let server = ArchiveTarget::Server { server_id: "srv".into(), server_name: "Srv".into(), channels: vec![("ch".into(), "ch".into()), ("other".into(), "other".into())] };
        let d = export_on(&s, tmp.path(), server, "dev-a");
        let per: Vec<_> = d.manifest.channels.iter().map(|c| (c.history_checked_from, c.history_checked_at)).collect();
        assert_eq!(per, vec![(Some(now - 120_000), Some(now - 1_000)), (None, None)]);
        assert_eq!(d.manifest.history_checked_at, None, "a server archive states it per channel");
        let plain = crate::archive::loader::load_archive(&export_archive(&s, &NativeKeypair::from_secret_bytes(&[7; 32]), single("ch"), FileMode::Placeholder, tmp.path()).unwrap()).unwrap();
        assert_eq!(plain.manifest.history_checked_at, None, "an export naming no device stated a check");
    }

    /// A check that changed between the reads before and after the rows is stated by
    /// neither: the line never names a comparison the rows may not match.
    #[test]
    fn a_check_changed_between_the_two_reads_is_dropped() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("check.db");
        let s = store_at(&path);
        let now = crate::node::frame_auth::now_ms();
        post(&s, "ch", "m1", now - 60_000);
        let other = store_at(&path);
        between_reads_run(move |stage| if stage == "before" { other.note_channel_check("srv", "ch", now - 120_000, now - 1_000, "w", "dev-a").unwrap() });
        let (_, _, check) = read_consistently(&s, false, || rows_and_history(&s, "srv", "ch", Some("dev-a"))).unwrap();
        no_between_reads();
        assert_eq!(check, None, "a check landing between the reads was stated");
        let (_, _, check) = read_consistently(&s, false, || rows_and_history(&s, "srv", "ch", Some("dev-a"))).unwrap();
        assert_eq!(check, Some((now - 120_000, now - 1_000)), "control: a steady check is stated");
    }

    /// Loaders read a check leniently (an unreadable date states none), and the viewer
    /// shows both dates or neither, never past a day after the export.
    #[test]
    fn old_loaders_ignore_the_check_fields() {
        let manifest: ArchiveManifest = serde_json::from_value(serde_json::json!({
            "format_version": 2, "archive_type": "channel", "exporter_peer_id": "x", "export_timestamp": T,
            "message_count": 0, "file_mode": "placeholder", "participants": [],
            "history_checked_from": 1.5, "history_checked_at": T,
        }))
        .unwrap();
        assert_eq!((manifest.history_checked_from, manifest.history_checked_at), (None, Some(T)));
        assert_eq!(shown_check(manifest.history_checked_from, manifest.history_checked_at, T), (None, None), "one date alone was shown");
        assert_eq!(shown_check(Some(T - 1), Some(T), T), (Some(T - 1), Some(T)));
        assert_eq!(shown_check(Some(T + 1), Some(T), T), (None, None), "a check from after its own date");
        assert_eq!(shown_check(Some(T), Some(T + 2 * 24 * 60 * 60 * 1000), T), (None, None), "a check past the export");
        // A pre-check manifest (no fields) loads as before.
        let old: ArchiveManifest = serde_json::from_value(serde_json::json!({
            "format_version": 2, "archive_type": "channel", "exporter_peer_id": "x", "export_timestamp": T,
            "message_count": 0, "file_mode": "placeholder", "participants": [],
        }))
        .unwrap();
        assert_eq!((old.history_checked_from, old.history_checked_at), (None, None));
        assert!(!serde_json::to_string(&old).unwrap().contains("history_checked"), "an absent check is written");
    }
}
