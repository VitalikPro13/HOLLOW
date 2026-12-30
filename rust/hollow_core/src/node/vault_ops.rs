use std::collections::HashMap;

use tokio::sync::mpsc;

use crate::crdt::server_state::ServerState;
use crate::crypto::{CryptoStore, MlsManager, OlmManager};
use super::crypto_handler::{
    peer_is_reachable, preferred_online_device, send_mls_broadcast, send_encrypted_message,
};
use super::types::*;

// ── 1. VaultDownloadFile ─────────────────────────────────────────────

/// What our own store can do for a download.
enum LocalShards {
    /// The file is in the cache now, at this path.
    Done(String),
    /// Shards to pull before a rebuild.
    Need(ShardsToPull),
}

/// `have` of the `need` shards a rebuild takes; each missing index with its holders
/// (placement identity, shard key).
struct ShardsToPull {
    have: usize,
    need: usize,
    missing: Vec<(u16, Vec<(String, String)>)>,
    manifest: Box<crate::vault::pipeline::VaultManifest>,
}

/// The manifest a download of `content_id` goes by, refused when no upload makes its shape.
fn manifest_for_download(
    cs: &crate::vault::content_store::ContentStore,
    content_id: &str,
) -> Result<(crate::vault::pipeline::VaultManifest, Option<HeardPull>), String> {
    let (manifest, heard) = download_manifest(cs, content_id)?
        .ok_or_else(|| format!("Manifest not found for {content_id}"))?;
    // A manifest stored before its shape was judged at ingest pulls nothing either.
    if let Some(why) = manifest.shape_refused() {
        hollow_log!("[HOLLOW-SECURITY] REFUSED download of vault content {content_id}: {why}");
        return Err(if manifest.original_size > crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE {
            "This file is too big to download. Hollow sends files up to 34 MB.".to_string()
        } else {
            "This file's vault record is damaged, so it can't be downloaded.".to_string()
        });
    }
    Ok((manifest, heard))
}

/// Where `content_id`'s shards are placed. Non-uploaders hold no placements: recompute
/// them as the uploader did.
fn placements_for(
    cs: &crate::vault::content_store::ContentStore,
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    content_id: &str,
) -> Vec<crate::vault::content_store::PlacementRecord> {
    let mut placements = cs.load_placements(content_id).unwrap_or_default();
    if placements.is_empty() {
        placements = todays_placements(server_states, server_id, content_id);
    }
    placements
}

/// Where a reader looks for `content_id`'s shards: worked out over today's members.
fn todays_placements(
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    content_id: &str,
) -> Vec<crate::vault::content_store::PlacementRecord> {
    let mut placements = Vec::new();
    if let Some(state) = server_states.get(server_id) {
        let members: Vec<String> = state.members_list().iter().map(|m| m.peer_id.clone()).collect();
        let pledges = state.pledges_by_member();
        let mode = crate::vault::adaptive::compute_adaptive_params(members.len());
        let computed = crate::vault::placement::place(content_id, &mode, &members, &pledges);
        placements = computed.iter().map(|sp| crate::vault::content_store::PlacementRecord {
            content_id: content_id.to_string(),
            shard_index: sp.shard_index,
            target_peer: sp.target_peer.clone(),
            server_id: server_id.to_string(),
            shard_key: sp.shard_key.clone(),
            stored_at: 0,
            confirmed: false,
        }).collect();
    }
    placements
}

/// The shards of `manifest` to pull, given which indices we hold.
fn shards_to_pull(
    manifest: crate::vault::pipeline::VaultManifest,
    placements: &[crate::vault::content_store::PlacementRecord],
    held: &[bool],
) -> ShardsToPull {
    let missing = (0..held.len())
        .filter(|idx| !held[*idx])
        .map(|idx| {
            let holders = placements.iter()
                .filter(|p| p.shard_index as usize == idx)
                .map(|p| (p.target_peer.clone(), p.shard_key.clone()))
                .collect();
            (idx as u16, holders)
        })
        .collect();
    ShardsToPull {
        have: held.iter().filter(|h| **h).count(),
        // Replication keeps the whole ciphertext as shard 0, so one copy rebuilds it.
        need: (manifest.k as usize).max(1),
        missing,
        manifest: Box::new(manifest),
    }
}

/// Rebuild `content_id` from the shards we hold, or say which to pull and from whom.
/// `local` is our master id, the identity placements name; `asked` the shard indices our
/// pulls of it asked for.
#[allow(clippy::too_many_arguments)]
fn local_shards(
    server_states: &HashMap<String, ServerState>,
    vault_dir: &std::path::Path,
    server_id: &str,
    content_id: &str,
    local: &str,
    asked: &std::collections::HashSet<u16>,
    db_path: &str,
    db_passphrase: &str,
) -> Result<LocalShards, String> {
    // What we sent and still hold whole needs no shard.
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase)
        && let Some(path) = own_whole_file(&store, content_id, local)
    {
        return Ok(LocalShards::Done(path.to_string_lossy().to_string()));
    }
    let cs = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, vault_dir)?;
    let (manifest, heard) = manifest_for_download(&cs, content_id)?;
    let ext = crate::vault::pipeline::ext_from_filename(&manifest.file_name);
    if let Some(cached_path) = crate::vault::pipeline::check_cache(content_id, &ext) {
        // The cache is keyed by content alone: the card this download is for is judged
        // again (another card may have come to name the content since).
        match cache_judged(&cs, content_id, &cached_path, heard.as_ref(), db_path, db_passphrase) {
            CacheHit::Stands => return Ok(LocalShards::Done(cached_path.to_string_lossy().to_string())),
            CacheHit::Refused(e) => return Err(e),
            CacheHit::Rebuild => {}
        }
    }
    let placements = placements_for(&cs, server_states, server_id, content_id);
    let need = (manifest.k as usize).max(1);
    let (mut packed, _) = gather_vault_shards(&cs, &manifest);
    if packed.iter().flatten().count() >= need {
        match rebuild_checked(&cs, content_id, &manifest, heard.as_ref(), &packed, db_path, db_passphrase) {
            Ok(plaintext) => {
                let path = crate::vault::pipeline::write_to_cache(content_id, &ext, &plaintext)?;
                return Ok(LocalShards::Done(path.to_string_lossy().to_string()));
            }
            Err(RebuildFailed::File(e)) => return Err(e),
            Err(RebuildFailed::Shards(e)) => {
                // The answers staged for it were this download's own pulls.
                cs.drop_staged(content_id, packed.len());
                let ours: std::collections::HashSet<u16> = placements.iter()
                    .filter(|p| super::resolver::resolve(&p.target_peer) == local)
                    .map(|p| p.shard_index)
                    .collect();
                // A handed manifest pins nothing: only copies this download pulled may go,
                // never one we held before it (another placement's, an older one's).
                let only = heard.is_some().then_some(asked);
                if drop_unpinned_shards(&cs, &manifest, &packed, &ours, only) == 0 {
                    // Nothing pulled for it fails it: nothing left to blame but a handed
                    // manifest's geometry.
                    if let Some(pull) = &heard {
                        pull.disproven(&cs, content_id);
                    }
                    return Err(e);
                }
                hollow_log!("[HOLLOW-VAULT] Rebuild of {content_id} failed ({e}): pulling its shards again");
                packed = gather_vault_shards(&cs, &manifest).0;
            }
        }
    }
    let held: Vec<bool> = packed.iter().map(Option::is_some).collect();
    Ok(LocalShards::Need(shards_to_pull(manifest, &placements, &held)))
}

/// The shards a pending download still lacks, read without loading a shard's bytes or
/// rebuilding anything (the 500 ms sweep's view; arrivals rebuild on their own path).
fn shards_still_missing(
    server_states: &HashMap<String, ServerState>,
    vault_dir: &std::path::Path,
    server_id: &str,
    content_id: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Result<ShardsToPull, String> {
    let cs = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, vault_dir)?;
    let (manifest, _) = manifest_for_download(&cs, content_id)?;
    let placements = placements_for(&cs, server_states, server_id, content_id);
    let n = (manifest.k as usize + manifest.m as usize).max(1);
    let held: Vec<bool> = (0..n).map(|si| slot_usable(&cs, &manifest, si as u16)).collect();
    Ok(shards_to_pull(manifest, &placements, &held))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_vault_download_file(
    server_states: &mut HashMap<String, crate::crdt::server_state::ServerState>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    vault_shard_asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    us: &str,
    server_id: String,
    content_id: String,
    // The person asked, so the download gets a fresh budget of pulls of its own.
    user_asked: bool,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-VAULT] VaultDownloadFile: cid={content_id} in {server_id}");
    if user_asked {
        person_asked_again(vault_shard_asks, &content_id);
    }

    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let asked = vault_shard_asks.pulls.get(&content_id).map(|book| book.asked.clone()).unwrap_or_default();
    match local_shards(server_states, &vault_dir, &server_id, &content_id, &bundle_keypair.peer_id(), &asked, db_path, db_passphrase) {
        Ok(LocalShards::Done(disk_path)) => {
            hollow_log!("[HOLLOW-VAULT] Download complete: {}", crate::log::redact_file(&disk_path));
            let _ = event_tx.send(NetworkEvent::VaultDownloadComplete {
                server_id, content_id, disk_path,
            }).await;
        }
        Ok(LocalShards::Need(pull)) => {
            ask_holders(
                server_states, pending_vault_downloads, vault_shard_asks, olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
                us, server_id, content_id, pull, db_path, db_passphrase,
            ).await;
        }
        Err(e) => {
            hollow_log!("[HOLLOW-VAULT] Download failed: {e}");
            let _ = event_tx.send(NetworkEvent::VaultDownloadFailed {
                server_id, content_id, error: e,
            }).await;
        }
    }
}

/// The sweep's walk on a pending download whose holder went silent or lacked its shard:
/// ask the next holders, and nothing more.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn walk_on_pending_download(
    server_states: &HashMap<String, ServerState>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    vault_shard_asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    us: &str,
    server_id: String,
    content_id: String,
    db_path: &str,
    db_passphrase: &str,
) {
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    match shards_still_missing(server_states, &vault_dir, &server_id, &content_id, db_path, db_passphrase) {
        Ok(pull) if pull.have >= pull.need => {}
        Ok(pull) => {
            pass_over_unlanded(vault_shard_asks, &content_id, &pull);
            ask_holders(
                server_states, pending_vault_downloads, vault_shard_asks, olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
                us, server_id, content_id, pull, db_path, db_passphrase,
            ).await;
        }
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::VaultDownloadFailed { server_id, content_id, error: e }).await;
        }
    }
}

/// Whom to ask for what `missing` lacks (index, shard key, device), and how many shards are
/// then on their way: the members a shard is placed on first, and only for what those
/// cannot give the file's `author`, one of its devices at a time.
fn plan_asks(
    asks: &ShardAsks,
    cid: &str,
    have: usize,
    need: usize,
    missing: &[(u16, Vec<(String, String)>)],
    author: &[String],
    device_of: impl Fn(&str) -> Option<String>,
) -> (Vec<(u16, String, String)>, usize) {
    // Its holder was asked a moment ago, or its bytes are on their way.
    let (on_way, idle): (Vec<_>, Vec<_>) = missing.iter().partition(|(si, _)| ask_in_flight(asks, cid, *si));
    let mut requested = on_way.len();
    let mut to_ask: Vec<(u16, String, String)> = Vec::new();
    let mut unplaced = Vec::new();
    for (si, holders) in idle {
        // Placements are MASTER-keyed: ask one concrete online DEVICE of the
        // first holder that never answered this content with a wrong shard.
        let holder = holders.iter()
            .filter(|(peer, _)| !holder_refuted(asks, cid, peer))
            .find_map(|(peer, sk)| device_of(peer).map(|dev| (sk, dev)));
        match holder {
            Some((sk, dev)) if have + requested < need => {
                to_ask.push((*si, sk.clone(), dev));
                requested += 1;
            }
            Some(_) => {}
            None => unplaced.push(*si),
        }
    }
    if let Some(dev) = author.iter().find(|dev| author_may_answer(asks, cid, dev)) {
        let mut coming = pieces_coming_from(asks, cid, dev) + to_ask.iter().filter(|(_, _, to)| to == dev).count();
        for si in unplaced {
            if have + requested >= need { break; }
            // One past the window waits for one of these to land.
            if coming < AUTHOR_PIECES_AT_ONCE {
                to_ask.push((si, crate::vault::content_store::shard_key(cid, si), dev.clone()));
                coming += 1;
            }
            requested += 1;
        }
    }
    (to_ask, requested)
}

/// Whether a download of `cid` that holds `have` shards and has `requested` coming can reach
/// the `need` of a rebuild, noted as running when it can. One that cannot never counts as
/// running, so what its asks bring stops at the pledge (`downloading`).
fn note_download(asks: &mut ShardAsks, sid: &str, cid: &str, have: usize, need: usize, requested: usize) -> bool {
    let runs = requested > 0 && have + requested >= need;
    if runs {
        let book = pull_book(asks, cid);
        (book.have, book.need, book.running) = (have, need, sid.to_string());
    }
    runs
}

/// Ask one holder for each shard a rebuild still lacks, one ask per shard at a time
/// (`plan_asks`), and end the download when they cannot add up to one.
#[allow(clippy::too_many_arguments)]
async fn ask_holders(
    server_states: &HashMap<String, ServerState>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    vault_shard_asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    us: &str,
    server_id: String,
    content_id: String,
    pull: ShardsToPull,
    db_path: &str,
    db_passphrase: &str,
) {
    let ShardsToPull { have, need, missing, manifest } = pull;
    let author = author_devices(server_states, ws_room_peers, &server_id, &manifest.creator_peer_id, us);
    let (to_ask, requested) = plan_asks(vault_shard_asks, &content_id, have, need, &missing, &author, |peer| {
        preferred_online_device(ws_room_peers, peer)
    });

    // Short of a rebuild this download ends, but the members here still hand over what they
    // hold: holders online one after another open a file at a later press. Such shards wait
    // under the pledge and `release_pulled`.
    let runs = note_download(vault_shard_asks, &server_id, &content_id, have, need, requested);
    let asked = to_ask.len();
    for (si, shard_key, dev) in to_ask {
        let envelope = MessageEnvelope::ShardRequest {
            sid: server_id.clone(),
            cid: content_id.clone(),
            si,
            sk: shard_key,
            target: None,
        };
        let json = serde_json::to_string(&envelope).unwrap_or_default();
        stamp_shard_ask(vault_shard_asks, &content_id, si, &dev, us, Some(&manifest));
        if author.contains(&dev) {
            wait_longer_for(vault_shard_asks, &content_id, si);
        }
        send_encrypted_message(
            &mut *olm, crypto_store,
            &dev, &json, event_tx,
            ws_cmd_tx, ws_room_peers,
        ).await;
        hollow_log!("[HOLLOW-VAULT] Requested shard si={si} from {dev}");
    }
    if !runs {
        let online_holders = have + requested;
        drop_unheld_candidate(vault_shard_asks, &content_id, online_holders, db_path, db_passphrase);
        let why = author_out_of_reach(vault_shard_asks, &content_id, &author);
        pending_vault_downloads.remove(&content_id);
        let _ = event_tx.send(NetworkEvent::VaultDownloadFailed {
            server_id, content_id,
            error: format!("{online_holders}/{need} shard holders online, {why}"),
        }).await;
        return;
    }
    pending_vault_downloads.insert(content_id.clone(), (server_id.clone(), need, requested));
    hollow_log!("[HOLLOW-VAULT] Asked for {asked} shards of {content_id} (have {have}, need {need})");
    let _ = event_tx.send(NetworkEvent::VaultDownloadProgress {
        server_id, content_id,
        phase: FETCHING.into(),
        progress: have as f32 / need as f32,
    }).await;
}

/// The phase of a download whose shards are on their way.
pub(crate) const FETCHING: &str = "fetching";

/// Shards one download pulls from a file's author at once, so that a phone on a slow
/// uplink lands each in time and one asker never fills its relay places.
pub(crate) const AUTHOR_PIECES_AT_ONCE: usize = 4;

/// Why a file's author gave a download nothing. The app tells them apart by these words
/// (`vaultFailureLine`).
pub(crate) const AUTHOR_OFFLINE: &str = "author offline";
pub(crate) const AUTHOR_HAS_NONE: &str = "author has no copy";
pub(crate) const AUTHOR_SILENT: &str = "author did not answer";

/// The devices a download may ask for the shards nobody else gives: `author`'s, online now,
/// never this one. An author who left the server or whom we blocked is not asked.
fn author_devices(
    server_states: &HashMap<String, ServerState>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_id: &str,
    author: &str,
    us: &str,
) -> Vec<String> {
    let author = super::resolver::resolve(author);
    if !server_states.get(server_id).is_some_and(|s| s.is_member(&author)) || super::blocklist::is_blocked(&author) {
        return Vec::new();
    }
    let mut devices = super::crypto_handler::online_devices_for(ws_room_peers, &author);
    devices.retain(|dev| dev != us && !super::resolver::is_bare_master(dev));
    devices.sort();
    devices.dedup();
    devices
}

/// Whether the author's `device` may still be asked for `cid`: once it lacked a shard,
/// stayed silent or sent a wrong one, never again until the person asks anew.
fn author_may_answer(asks: &ShardAsks, cid: &str, device: &str) -> bool {
    asks.pulls.get(cid).is_none_or(|book| {
        !book.passed.contains_key(device) && !book.refuted.contains(&super::resolver::resolve(device))
    })
}

/// Shards of `cid` asked of `device` or streaming from it.
fn pieces_coming_from(asks: &ShardAsks, cid: &str, device: &str) -> usize {
    let of_cid = |key: &str| key.rsplit_once(':').is_some_and(|(c, _)| c == cid);
    asks.asks.iter().filter(|(key, ask)| of_cid(key) && ask.device == device).count()
        + asks.streaming.iter().filter(|(key, s)| of_cid(key) && s.device == device).count()
}

fn author_out_of_reach(asks: &ShardAsks, cid: &str, author: &[String]) -> &'static str {
    let lacked = |dev: &String| asks.pulls.get(cid).is_some_and(|book| book.passed.get(dev) == Some(&Passed::Lacks));
    match author {
        [] => AUTHOR_OFFLINE,
        all if all.iter().all(lacked) => AUTHOR_HAS_NONE,
        _ => AUTHOR_SILENT,
    }
}

/// A download whose rebuild dropped shards it has to pull again, with the holder whose
/// answer was not the shard, when one was.
pub(crate) struct VaultRepull {
    pub server_id: String,
    pub content_id: String,
    pub refuted: Option<String>,
}

/// Pull a download's missing shards afresh: at most `MAX_VAULT_REPULLS` times on its own,
/// never again from a holder that answered it with a wrong shard.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_vault_repull(
    server_states: &mut HashMap<String, crate::crdt::server_state::ServerState>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    vault_shard_asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    us: &str,
    repull: VaultRepull,
    db_path: &str,
    db_passphrase: &str,
) {
    let VaultRepull { server_id, content_id, refuted } = repull;
    if let Some(holder) = &refuted {
        refute_holder(vault_shard_asks, &content_id, holder);
    }
    pending_vault_downloads.remove(&content_id);
    if !take_repull(vault_shard_asks, &content_id) {
        hollow_log!("[HOLLOW-VAULT] Gave up on {content_id} after {MAX_VAULT_REPULLS} fresh pulls");
        // Every pull failed a handed manifest: its geometry is as likely at fault as the
        // holders, so the card tries its next candidate or asks again.
        let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
        if let Some(pull) = heard_pull(&content_id)
            && let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir)
        {
            pull.disproven(&cs, &content_id);
        }
        let _ = event_tx.send(NetworkEvent::VaultDownloadFailed {
            server_id, content_id,
            error: "The copies of this file online are damaged. Try again later.".into(),
        }).await;
        return;
    }
    hollow_log!("[HOLLOW-VAULT] Pulling the shards of {content_id} afresh");
    Box::pin(handle_vault_download_file(
        server_states, pending_vault_downloads, vault_shard_asks, olm, crypto_store, mls,
        event_tx, ws_cmd_tx, ws_room_peers, bundle_keypair, us,
        server_id, content_id, false, db_path, db_passphrase,
    ))
    .await;
}

// ── 2. VaultUploadFile ───────────────────────────────────────────────

/// An upload refused when no one else can give members the file.
pub(crate) const UPLOAD_LOST: &str = "Members can't open this file";

/// The error of an upload a restricted channel stops: [`UPLOAD_LOST`] unless the sender
/// holds the file whole, where members pull it as they do any restricted file.
///
/// With no card row yet, a send still under way sees the restriction and keeps its copy;
/// a video's card comes only after its upload and is just the preview picture.
fn restricted_upload_error(message_id: &str, mime_type: &str, db_path: &str, db_passphrase: &str) -> &'static str {
    let cards: Vec<_> = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .and_then(|ms| ms.get_files_for_message(message_id))
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.video_thumb.is_none())
        .collect();
    let kept = if cards.is_empty() {
        !mime_type.starts_with("video/")
    } else {
        cards.iter().any(|f| f.disk_path.is_some())
    };
    if kept { "Files in a restricted channel are not stored in the vault" } else { UPLOAD_LOST }
}

/// Tells the app, and the call that waits for the upload, that it failed.
async fn upload_failed(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ended: super::types::VaultUploadEnded,
    server_id: String,
    content_id: String,
    error: String,
) {
    hollow_log!("[HOLLOW-VAULT] Upload of {content_id} failed: {error}");
    if let Some(ended) = ended {
        let _ = ended.send(Err(error.clone()));
    }
    let _ = event_tx.send(NetworkEvent::VaultUploadFailed { server_id, content_id, error }).await;
}

/// Drops our shards and records of an upload that sent nothing, and the video kept for it.
fn forget_upload(cs: &crate::vault::content_store::ContentStore, server_id: &str, content_id: &str, file_name: &str) {
    if let Some(path) = kept_video_name(content_id, file_name).and_then(|name| crate::storage::messages::kept_video_path(&name)) {
        let _ = super::at_rest::remove(&path);
    }
    let _ = cs.delete_content(server_id, content_id);
    let _ = cs.delete_placements(server_id, content_id);
    let _ = cs.delete_manifest(content_id);
}

pub(crate) async fn handle_vault_upload_file(
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    file_name: String,
    mime_type: String,
    message_id: String,
    ciphertext: Vec<u8>,
    aes_key: Vec<u8>,
    aes_nonce: Vec<u8>,
    original_size: u64,
    content_id: String,
    ended: super::types::VaultUploadEnded,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-VAULT] VaultUploadFile: cid={content_id} in {server_id}/{channel_id}");

    // Snapshot membership and pledges on the loop, then hop the Reed-Solomon encode
    // (up to 34MB of CPU) and the shard disk writes onto the blocking pool: this
    // used to freeze the event loop for the largest CPU+disk unit in the codebase.
    let Some(state) = server_states.get(&server_id) else {
        let error = format!("Server {server_id} not found");
        return upload_failed(event_tx, ended, server_id, content_id, error).await;
    };
    // A restricted channel's file never enters the vault: the manifest (and so the
    // key) goes to the whole server, and shards to every member.
    if state.channel_uses_subgroup(&channel_id) {
        let error = restricted_upload_error(&message_id, &mime_type, db_path, db_passphrase).into();
        return upload_failed(event_tx, ended, server_id, content_id, error).await;
    }
    let local_peer = local_peer_str.to_string();

    // Build members + pledges from server state
    let all_members: Vec<String> = state.members.keys().cloned().collect();
    let pledges = state.pledges_by_member();

    // Upload guard: if not enough peers are online for erasure coding,
    // fall back to replication among online peers only.
    let online_members: Vec<String> = all_members.iter()
        .filter(|m| *m == &local_peer || peer_is_reachable(&ws_room_peers, m))
        .cloned()
        .collect();
    let mode = crate::vault::adaptive::compute_adaptive_params(all_members.len());
    let use_fallback = if let crate::vault::adaptive::VaultMode::ErasureCoding { k, m } = &mode {
        online_members.len() < *k + *m
    } else {
        false
    };
    let fallback_info = if use_fallback {
        if let crate::vault::adaptive::VaultMode::ErasureCoding { k, m } = &mode {
            Some((online_members.len(), *k + *m))
        } else { None }
    } else { None };
    let members = if use_fallback {
        hollow_log!("[HOLLOW-VAULT] Upload guard: {} online < k+m for {} total members — falling back to replication", online_members.len(), all_members.len());
        online_members
    } else {
        all_members
    };

    let key: [u8; 32] = match aes_key.try_into() {
        Ok(k) => k,
        Err(_) => {
            return upload_failed(event_tx, ended, server_id, content_id, "Invalid AES key length".into()).await;
        }
    };
    let nonce: [u8; 12] = match aes_nonce.try_into() {
        Ok(n) => n,
        Err(_) => {
            return upload_failed(event_tx, ended, server_id, content_id, "Invalid AES nonce length".into()).await;
        }
    };

    let cmd_tx = cmd_tx.clone();
    let event_tx = event_tx.clone();
    let db_path = db_path.to_string();
    let db_passphrase = db_passphrase.to_string();
    tokio::spawn(async move {
        let sid = server_id.clone();
        let cid = content_id.clone();
        let chid = channel_id.clone();
        let mid = message_id.clone();
        let prepared = tokio::task::spawn_blocking(move || -> Result<crate::vault::pipeline::UploadPlan, String> {
            // Prepare upload plan (single call — reused for both local storage
            // and remote distribution).
            let plan = crate::vault::pipeline::prepare_upload(
                &ciphertext, &content_id, &key, &nonce,
                &file_name, &mime_type, &channel_id,
                original_size, &local_peer,
                &members, &pledges, &message_id,
            )?;

            // Open ContentStore for local operations
            let data_dir = crate::identity::data_dir().unwrap_or_default();
            let vault_dir = data_dir.join("vault");
            let cs = crate::vault::content_store::ContentStore::open(&db_path, &db_passphrase, &vault_dir)?;

            // Store local shards
            let tier = crate::vault::content_store::StorageTier::from_str(&plan.manifest.storage_tier);
            let kept = (|| {
                keep_whole_video(&message_id, &content_id, &file_name, &ciphertext, &key, &nonce, &db_path, &db_passphrase)?;
                for placement in plan.placements.iter().filter(|p| p.target_peer == local_peer) {
                    if let Some((_, shard_data)) = plan.shards.iter().find(|(idx, _)| *idx == placement.shard_index) {
                        cs.store_shard(
                            &server_id, &content_id, placement.shard_index,
                            plan.manifest.k, plan.manifest.m, plan.manifest.original_size,
                            tier, shard_data,
                        )?;
                    }
                }
                cs.save_placements(&server_id, &content_id, &plan.placements)?;
                cs.save_manifest(&server_id, &channel_id, &plan.manifest)
            })();
            if let Err(e) = kept {
                forget_upload(&cs, &server_id, &content_id, &file_name);
                // The words the app knows a full disk by (`kRefusedSave`).
                return Err(format!("Failed to save the file: {e}"));
            }

            Ok(plan)
        })
        .await
        .map_err(|e| format!("Vault prepare task panicked: {e}"))
        .and_then(|r| r);

        match prepared {
            Err(e) => upload_failed(&event_tx, ended, sid, cid, e).await,
            Ok(plan) => {
                let _ = cmd_tx.send(super::types::NodeCommand::VaultUploadPrepared(Box::new(
                    super::types::VaultUploadPreparedPayload {
                        server_id: sid, channel_id: chid, content_id: cid,
                        message_id: mid, plan, fallback_info, ended,
                    },
                ))).await;
            }
        }
    });
}

/// Whether the shards of `plan` placed on a peer that `is_here` rebuild its file.
fn lands_whole(plan: &crate::vault::pipeline::UploadPlan, is_here: impl Fn(&str) -> bool) -> bool {
    let landing: std::collections::HashSet<u16> =
        plan.placements.iter().filter(|p| is_here(&p.target_peer)).map(|p| p.shard_index).collect();
    // Replication keeps the whole ciphertext as shard 0 (`k` = 0).
    landing.len() >= (plan.manifest.k as usize).max(1)
}

/// Resume a vault upload after off-loop erasure coding: shard distribution,
/// manifest broadcast, file-record link, completion event.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_vault_upload_prepared(
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut super::file_handler::WebrtcSends,
    local_peer_str: &str,
    device_peer_id: &str,
    server_id: String,
    channel_id: String,
    content_id: String,
    message_id: String,
    plan: crate::vault::pipeline::UploadPlan,
    fallback_info: Option<(usize, usize)>,
    ended: super::types::VaultUploadEnded,
    db_path: &str,
    db_passphrase: &str,
) {
    // Its caller stopped waiting and called the file not sent: a second try uploads it
    // anew, so this one must not land beside it.
    if ended.as_ref().is_some_and(|ended| ended.is_closed()) {
        let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
        if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
            forget_upload(&cs, &server_id, &content_id, &plan.manifest.file_name);
        }
        return upload_failed(event_tx, ended, server_id, content_id, "The upload took too long".into()).await;
    }
    // Asked again: the encode ran off the loop, and a channel restricted (or a server
    // left) meanwhile must not have its key and shards sent to every member.
    if !server_states.get(&server_id).is_some_and(|s| !s.channel_uses_subgroup(&channel_id)) {
        hollow_log!("[HOLLOW-VAULT] Upload of {content_id} stopped: the channel became restricted, or the server is gone");
        let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
        if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
            forget_upload(&cs, &server_id, &content_id, &plan.manifest.file_name);
        }
        let error = restricted_upload_error(&message_id, &plan.manifest.mime_type, db_path, db_passphrase).into();
        return upload_failed(event_tx, ended, server_id, content_id, error).await;
    }
    // The post may be gone, or its server refused by the relay, since the encode began. The
    // shards are asked about here and not by the sealing stage: a stream names no server, so
    // it would leave through any other room we share with a holder.
    let stopped = if super::relay_denial::denied(&server_id) {
        Some("This server isn't available on this relay")
    } else if !message_id.is_empty()
        && crate::storage::MessageStore::lease(db_path, db_passphrase).map_or(true, |ms| super::file_handler::post_deleted(&ms, &message_id))
    {
        Some("The message was deleted")
    } else {
        None
    };
    if let Some(error) = stopped {
        let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
        if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
            forget_upload(&cs, &server_id, &content_id, &plan.manifest.file_name);
        }
        return upload_failed(event_tx, ended, server_id, content_id, error.into()).await;
    }
    // A share too small to rebuild from is a file nobody can ever open, and whole copies
    // left with the members online (`fallback_info`) are found by nobody else: a reader
    // works the holders out over all members. While the sender still holds one whole, it
    // stays the one members ask, and the card stays unlinked.
    let reachable = |peer: &str| peer == local_peer_str || preferred_online_device(ws_room_peers, peer).is_some();
    if (fallback_info.is_some() || !lands_whole(&plan, reachable))
        && let Some(state) = server_states.get(&server_id)
        && let Ok(ms) = crate::storage::MessageStore::lease(db_path, db_passphrase)
        && !super::file_handler::whole_copies(&ms, state, &channel_id, &message_id, local_peer_str).is_empty()
    {
        let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
        if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
            forget_upload(&cs, &server_id, &content_id, &plan.manifest.file_name);
        }
        drop(ms);
        return upload_failed(event_tx, ended, server_id, content_id, "Too few members are here to hold this file".into()).await;
    }
    {
        {
            // Emit replication fallback event if upload guard triggered.
            if let Some((online, needed)) = fallback_info {
                let _ = event_tx.send(NetworkEvent::VaultUploadReplicationFallback {
                    server_id: server_id.clone(), content_id: content_id.clone(),
                    online, needed,
                }).await;
            }
            // Distribute remote shards using the plan from the single prepare_upload() call.
            let local_peer = local_peer_str.to_string();
            for placement in &plan.placements {
                if placement.target_peer != local_peer {
                    if let Some((_, shard_data)) = plan.shards.iter().find(|(idx, _)| *idx == placement.shard_index) {
                            // The placement records the MASTER, but delivery goes
                            // to ONE concrete online device of it: the metadata Olm
                            // send and the byte stream must hit the SAME socket. A
                            // device without the shard replies found:false.
                            if let Some(dev) = preferred_online_device(&ws_room_peers, &placement.target_peer) {
                                // Send ShardStore metadata via MLS or Olm.
                                let envelope = MessageEnvelope::ShardStore {
                                    inner: Box::new(ShardStorePayload {
                                        sid: server_id.clone(), cid: content_id.clone(),
                                        si: placement.shard_index, sk: placement.shard_key.clone(),
                                        k: plan.manifest.k, m: plan.manifest.m,
                                        total_size: plan.manifest.original_size,
                                        tier: plan.manifest.storage_tier.clone(),
                                        data: String::new(),
                                        chunks: 0,
                                        target: None,
                                    }),
                                };
                                let json = serde_json::to_string(&envelope).unwrap_or_default();
                                send_encrypted_message(
                                    &mut *olm, crypto_store,
                                    &dev, &json, &event_tx,
                                    &ws_cmd_tx, &ws_room_peers,
                                ).await;

                                stream_shard(
                                    ws_cmd_tx, ws_room_peers,
                                    webrtc_peers, pending_webrtc_sends, event_tx,
                                    device_peer_id, &dev, (&server_id, &content_id), placement.shard_index, shard_data,
                                    super::ws_stream_transfer::RelayRank::Own,
                                ).await;
                                hollow_log!("[HOLLOW-VAULT] Streaming shard si={} ({} bytes) to {} (device {})", placement.shard_index, shard_data.len(), placement.target_peer, dev);
                            }
                    }
                }
            }

            // Broadcast manifest via MLS (or Olm fallback).
            if let Some(state) = server_states.get(&server_id) {
                let manifest_json = serde_json::to_string(&plan.manifest).unwrap_or_default();
                let manifest_envelope = MessageEnvelope::VaultManifestBroadcast {
                    sid: server_id.clone(),
                    cid: content_id.clone(),
                    chid: channel_id.clone(),
                    manifest: manifest_json,
                };
                // MLS to the group when we hold it, PLUS the Olm copy to exactly
                // the online member devices that hold no leaf in it. Measuring OUR
                // own encrypt says nothing about the receiver's ability to decrypt,
                // and a leaf-less member never learned the manifest existed. Never
                // a plaintext fallback here: the manifest is encrypted content.
                let mls_ok = mls.as_ref().is_some_and(|m| m.has_group(&server_id));
                if mls_ok
                    // On the channel's ring, as its card, so a member away right now can get both
                    // from the catch-up. Not always: no ring with catch-up off or once it aged out,
                    // no key once the group's epoch moved, and no replay from before a later post
                    // a push fetch stored. Nothing hands the manifest over after that.
                    && let Err(e) = super::crypto_handler::send_mls_broadcast_topic(
                        mls.as_mut().unwrap(), ws_cmd_tx, &server_id, &channel_id,
                        &super::ring_auth::topic(state, &channel_id), false,
                        &manifest_envelope, crypto_store, Some(state),
                    )
                {
                    hollow_log!("[HOLLOW-MLS] VaultManifest broadcast failed: {e}");
                }
                let leafless = super::crypto_handler::leafless_member_devices(
                    mls, &server_id, state, &ws_room_peers, &local_peer,
                );
                if !leafless.is_empty() {
                    let manifest_env_json = serde_json::to_string(&manifest_envelope).unwrap_or_default();
                    // Olm is per-device: send to each leaf-less online device.
                    for dev in &leafless {
                        if olm.has_session(dev) {
                            send_encrypted_message(
                                &mut *olm, crypto_store,
                                dev, &manifest_env_json, &event_tx,
                                &ws_cmd_tx, &ws_room_peers,
                            ).await;
                        }
                    }
                }
            }

            // Link vault content_id to the file record via message_id.
            if !message_id.is_empty()
                && let Ok(ms) = crate::storage::MessageStore::lease(db_path, db_passphrase)
                && let Err(e) = ms.set_file_content_id(&message_id, &content_id)
            {
                hollow_log!("[HOLLOW-VAULT] Could not link the card of {content_id}: {e}");
            }

            hollow_log!("[HOLLOW-VAULT] Upload complete: cid={content_id}");
            if let Some(ended) = ended {
                let _ = ended.send(Ok(()));
            }
            let _ = event_tx.send(NetworkEvent::VaultUploadComplete {
                server_id, content_id, channel_id,
            }).await;
        }
    }
}

// ── 3. DeleteVaultContent ────────────────────────────────────────────

pub(crate) async fn handle_delete_vault_content(
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    server_id: String,
    content_id: String,
    db_path: &str,
    db_passphrase: &str,
) {
    if let Some(state) = server_states.get(&server_id) {
        let local_peer = local_peer_str.to_string();
        if !state.has_permission(&local_peer, crate::crdt::operations::Permission::MANAGE_SERVER) {
            hollow_log!("[HOLLOW-VAULT] Permission denied: cannot delete vault content in {server_id}");
            return;
        }

        hollow_log!("[HOLLOW-VAULT] Deleting vault content {content_id} in {server_id}");

        // Delete local shards and placements
        let data_dir = crate::identity::data_dir().unwrap_or_default();
        let vault_dir = data_dir.join("vault");
        if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
            let _ = cs.delete_content(&server_id, &content_id);
            let _ = cs.delete_placements(&server_id, &content_id);
        }

        // Broadcast ShardDelete to connected server members
        let delete_envelope = MessageEnvelope::ShardDelete {
            sid: server_id.clone(),
            cid: content_id.clone(),
        };
        // MLS to the group when we hold it, PLUS the Olm copy to exactly the online
        // member devices that hold no leaf in it. Same complement rule as the
        // manifest broadcast: a leaf-less member keeping a shard we just deleted
        // would hold it forever. Never a plaintext fallback: encrypted content.
        let mls_ok = mls.as_ref().is_some_and(|m| m.has_group(&server_id));
        if mls_ok
            && let Err(e) = send_mls_broadcast(mls.as_mut().unwrap(), ws_cmd_tx, &server_id, &delete_envelope, crypto_store, Some(state))
        {
            hollow_log!("[HOLLOW-MLS] ShardDelete broadcast failed: {e}");
        }
        let leafless = super::crypto_handler::leafless_member_devices(
            mls, &server_id, state, &ws_room_peers, &local_peer,
        );
        if !leafless.is_empty() {
            let delete_json = serde_json::to_string(&delete_envelope).unwrap_or_default();
            for dev in &leafless {
                if olm.has_session(dev) {
                    send_encrypted_message(
                        &mut *olm, crypto_store,
                        dev, &delete_json, &event_tx,
                        &ws_cmd_tx, &ws_room_peers,
                    ).await;
                }
            }
        }

        let _ = event_tx.send(NetworkEvent::ShardDeleted {
            server_id,
            content_id,
        }).await;
    }
}

// ── 4. RequestShardFromPeer ──────────────────────────────────────────

pub(crate) async fn handle_request_shard_from_peer(
    vault_shard_asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    us: &str,
    server_id: String,
    content_id: String,
    shard_index: u16,
    shard_key: String,
    target_peer: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-VAULT] RequestShardFromPeer: cid={content_id} si={shard_index} from {target_peer}");
        // MASTER-keyed placement target → concrete online device (Olm sessions and
        // sockets are per-DEVICE; the bare master has neither).
        match preferred_online_device(&ws_room_peers, &target_peer) {
            None => {
                hollow_log!("[HOLLOW-VAULT] Cannot request shard: peer {target_peer} not reachable");
                let _ = event_tx.send(NetworkEvent::ShardRequestFailed {
                    server_id, content_id, shard_index,
                    error: "Peer not reachable".into(),
                }).await;
            }
            Some(dev) => {
                let envelope = MessageEnvelope::ShardRequest {
                    sid: server_id.clone(),
                    cid: content_id.clone(),
                    si: shard_index,
                    sk: shard_key,
                    target: None,
                };
                let json = serde_json::to_string(&envelope).unwrap_or_default();
                let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
                let manifest = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir)
                    .ok()
                    .and_then(|cs| cs.load_manifest(&content_id).ok().flatten());
                stamp_shard_ask(vault_shard_asks, &content_id, shard_index, &dev, us, manifest.as_ref());
                send_encrypted_message(
                    &mut *olm, crypto_store,
                    &dev, &json, &event_tx,
                    &ws_cmd_tx, &ws_room_peers,
                ).await;
            }
        }
}

// ── 5. StoreShardOnPeer ──────────────────────────────────────────────

pub(crate) async fn handle_store_shard_on_peer(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut super::file_handler::WebrtcSends,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    server_id: String,
    content_id: String,
    shard_index: u16,
    shard_key: String,
    k: u16,
    m: u16,
    total_data_size: u64,
    storage_tier: String,
    data: Vec<u8>,
    target_peer: String,
) {
    hollow_log!("[HOLLOW-VAULT] StoreShardOnPeer: cid={content_id} si={shard_index} -> {target_peer}");

        // MASTER-keyed target → one concrete online device; metadata + byte
        // stream must hit the SAME socket.
        match preferred_online_device(&ws_room_peers, &target_peer) {
            None => {
                hollow_log!("[HOLLOW-VAULT] Cannot store shard: peer {target_peer} not reachable");
                let _ = event_tx.send(NetworkEvent::ShardStoreFailed {
                    server_id: server_id.clone(),
                    content_id: content_id.clone(),
                    shard_index,
                    target_peer: target_peer.clone(),
                    error: "Peer not reachable".into(),
                }).await;
            }
            Some(dev) => {
                // Send ShardStore metadata via MLS or Olm fallback.
                let envelope = MessageEnvelope::ShardStore {
                    inner: Box::new(ShardStorePayload {
                        sid: server_id.clone(),
                        cid: content_id.clone(),
                        si: shard_index,
                        sk: shard_key.clone(),
                        k,
                        m,
                        total_size: total_data_size,
                        tier: storage_tier.clone(),
                        data: String::new(),
                        chunks: 0,
                        target: None,
                    }),
                };
                let json = serde_json::to_string(&envelope).unwrap_or_default();
                send_encrypted_message(
                    &mut *olm, crypto_store,
                    &dev, &json, &event_tx,
                    &ws_cmd_tx, &ws_room_peers,
                ).await;

                stream_shard(
                    ws_cmd_tx, ws_room_peers,
                    webrtc_peers, pending_webrtc_sends, event_tx,
                    device_peer_id, &dev, (&server_id, &content_id), shard_index, &data,
                    super::ws_stream_transfer::RelayRank::Own,
                ).await;
                hollow_log!("[HOLLOW-VAULT] Streaming shard si={shard_index} ({} bytes) to {target_peer} (device {dev})", data.len());
            }
        }
}

// ── 6. InitiateRecoveryPool ──────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_initiate_recovery_pool(
    recovery_pool_state: &mut Option<crate::node::recovery_pool::RecoveryPoolState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    device_peer_id: &str,
    server_id: String,
    token: String,
    db_path: &str,
    db_passphrase: &str,
) {
    let room_code = crate::node::recovery_pool::pool_room(&server_id, &token);
    hollow_log!("[RECOVERY-POOL] Initiating pool for server {} — room {}", server_id, room_code);

    // Join the WSS relay room for this recovery pool.
    let _ = ws_cmd_tx.send(crate::node::ws_client::WsCommand::JoinRoom {
        room_code: room_code.clone(),
    });

    // Build local shard inventory.
    let data_dir = crate::identity::data_dir().unwrap_or_default();
    let vault_dir = data_dir.join("vault");
    let inventory = if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
        crate::node::recovery_pool::build_local_inventory(&cs, &server_id)
    } else {
        crate::node::recovery_pool::MemberInventory::empty()
    };
    let invite_link = format!("hollow://recovery?server={}&token={}", server_id, token);

    // Initialize pool state.
    let mut pool = crate::node::recovery_pool::RecoveryPoolState::new(
        server_id.clone(),
        token.clone(),
        true,
        device_peer_id.to_string(),
        inventory,
    );
    // Populate manifest metadata for transfer plan computation.
    if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
        pool.populate_from_content_store(&cs);
    }
    *recovery_pool_state = Some(pool);

    let _ = event_tx.send(NetworkEvent::RecoveryPoolCreated {
        server_id,
        invite_link,
    }).await;
}

// ── 7. JoinRecoveryPool ──────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_join_recovery_pool(
    recovery_pool_state: &mut Option<crate::node::recovery_pool::RecoveryPoolState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    device_peer_id: &str,
    server_id: String,
    token: String,
    db_path: &str,
    db_passphrase: &str,
) {
    let room_code = crate::node::recovery_pool::pool_room(&server_id, &token);
    hollow_log!("[RECOVERY-POOL] Joining pool for server {} — room {}", server_id, room_code);

    // Join the WSS relay room.
    let _ = ws_cmd_tx.send(crate::node::ws_client::WsCommand::JoinRoom {
        room_code: room_code.clone(),
    });

    // Build local inventory and send RecoveryHello.
    let data_dir = crate::identity::data_dir().unwrap_or_default();
    let vault_dir = data_dir.join("vault");
    let inventory = if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
        crate::node::recovery_pool::build_local_inventory(&cs, &server_id)
    } else {
        crate::node::recovery_pool::MemberInventory::empty()
    };

    let hello = HavenMessage::RecoveryHello {
        server_id: server_id.clone(),
        manifest_ids: inventory.manifest_ids.clone(),
        shard_inventory_json: serde_json::to_string(&inventory.shards).unwrap_or_default(),
    };
    if let Some(hello_bytes) = crate::node::recovery_pool::seal_control(&server_id, &token, device_peer_id, &hello) {
        let _ = ws_cmd_tx.send(crate::node::ws_client::WsCommand::SendToRoom {
            room_code: room_code.clone(),
            data: hello_bytes,
        });
    }

    // Initialize pool state (not initiator).
    let mut pool = crate::node::recovery_pool::RecoveryPoolState::new(
        server_id.clone(),
        token.clone(),
        false,
        device_peer_id.to_string(),
        inventory,
    );
    if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
        pool.populate_from_content_store(&cs);
    }
    *recovery_pool_state = Some(pool);

    let _ = event_tx.send(NetworkEvent::RecoveryPoolJoined {
        server_id,
    }).await;
}

// ── 8. StopRecoveryPool ──────────────────────────────────────────────

pub(crate) async fn handle_stop_recovery_pool(
    recovery_pool_state: &mut Option<crate::node::recovery_pool::RecoveryPoolState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    device_peer_id: &str,
    server_id: String,
) {
    hollow_log!("[RECOVERY-POOL] Stopping pool for server {}", server_id);
    if let Some(pool) = recovery_pool_state.take() {
        let room_code = pool.room_code();
        // Broadcast stop message.
        if let Some(stop_bytes) = pool.seal(device_peer_id, &HavenMessage::RecoveryStop) {
            let _ = ws_cmd_tx.send(crate::node::ws_client::WsCommand::SendToRoom {
                room_code: room_code.clone(),
                data: stop_bytes,
            });
        }
        // Leave the room.
        let _ = ws_cmd_tx.send(crate::node::ws_client::WsCommand::LeaveRoom {
            room_code,
        });
    }
    let _ = event_tx.send(NetworkEvent::RecoveryPoolStopped {
        server_id,
    }).await;
}

/// Plan the pool's transfers when we are its coordinator. The room never echoes a frame
/// to its sender, so we carry out our own part ourselves, after the plan is on its way so
/// that a member we stream to holds the plan before our bytes.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn coordinate_recovery(
    pool: &crate::node::recovery_pool::RecoveryPoolState,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    server_states: &HashMap<String, ServerState>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_peer_str: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if !pool.is_coordinator() || pool.members.len() < 2 {
        return;
    }
    let plan = pool.compute_transfer_plan();
    if plan.is_empty() {
        return;
    }
    hollow_log!("[RECOVERY-POOL] Coordinator: broadcasting transfer plan with {} assignments", plan.len());
    let msg = HavenMessage::RecoveryTransferPlan { plan_json: serde_json::to_string(&plan).unwrap_or_default() };
    if let Some(bytes) = pool.seal(&pool.local_device, &msg) {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendToRoom { room_code: pool.room_code(), data: bytes });
    }
    apply_recovery_plan(
        pool, &plan, pending_shard_streams, pending_vault_downloads, server_states, ws_cmd_tx, local_peer_str,
        db_path, db_passphrase,
    )
    .await;
}

/// Our part of the coordinator's `plan`: wait for each shard planned for us, from its
/// planned source alone, and stream each one we hold to the member it is planned for.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_recovery_plan(
    pool: &crate::node::recovery_pool::RecoveryPoolState,
    plan: &[crate::node::recovery_pool::TransferAssignment],
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    server_states: &HashMap<String, ServerState>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_peer_str: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[RECOVERY-POOL] Processing {} transfer assignments", plan.len());
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else {
        return;
    };
    for assignment in plan {
        // The id names our shard files and temps.
        if !crate::vault::content_store::is_content_id(&assignment.content_id) {
            hollow_log!("[HOLLOW-SECURITY] Skipped a transfer assignment: not a content id");
            continue;
        }
        let sk = crate::vault::content_store::shard_key(&assignment.content_id, assignment.shard_index);
        if assignment.dest_peer == pool.local_device
            && let Some(meta) = pool.manifest_meta.get(&assignment.content_id)
        {
            if cs.has_shard(&sk).unwrap_or(false) {
                continue;
            }
            let key = format!("{}:{}", assignment.content_id, assignment.shard_index);
            pending_shard_streams.insert(key, PendingShardStream {
                server_id: pool.server_id.clone(),
                content_id: assignment.content_id.clone(),
                shard_index: assignment.shard_index,
                shard_key: sk.clone(),
                k: meta.k,
                m: meta.m,
                total_size: meta.total_data_size,
                tier: meta.storage_tier.clone(),
                sender: assignment.source_peer.clone(),
                stream_id: shard_stream_id(&assignment.content_id, assignment.shard_index, &assignment.source_peer, &pool.local_device),
                pledge: our_pledge(server_states, &pool.server_id, local_peer_str),
                asked: false,
                recovery: true,
            });
            // Rebuild the file once enough of its shards are here.
            pending_vault_downloads.entry(assignment.content_id.clone())
                .or_insert((pool.server_id.clone(), meta.k as usize, 0));
        }

        if assignment.source_peer == pool.local_device && pool.members.contains_key(&assignment.dest_peer) {
            let Ok(shard_bytes) = cs.read_shard_unchecked(&pool.server_id, &sk) else { continue };
            hollow_log!("[RECOVERY-POOL] Sending shard {}:{} ({} bytes) to {}",
                assignment.content_id, assignment.shard_index, shard_bytes.len(), assignment.dest_peer);
            super::ws_stream_transfer::ws_stream_send_bytes(
                ws_cmd_tx,
                &pool.local_device,
                &pool.room_code(),
                &assignment.dest_peer,
                &super::ws_stream_transfer::StreamKind::Shard { shard_index: assignment.shard_index },
                &shard_stream_id(&assignment.content_id, assignment.shard_index, &pool.local_device, &assignment.dest_peer),
                &shard_bytes,
                // A pool member's plan asks it, so it takes the caps an ask does.
                super::ws_stream_transfer::RelayRank::Member,
            ).await;

            let received = HavenMessage::RecoveryShardReceived {
                content_id: assignment.content_id.clone(),
                shard_index: assignment.shard_index,
            };
            if let Some(bytes) = pool.seal(&pool.local_device, &received) {
                let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendToRoom { room_code: pool.room_code(), data: bytes });
            }
        }
    }
}

/// Why a peer may not put shard `si` of `cid` for `sid` on our disk, `None` when it
/// may: the ONE gate for every shard write (store, response, migrate). A shard's
/// bytes never change once held, so a second writer is refused outright, and the
/// file rebuilt from shards is checked against its content id anyway.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shard_write_refused(
    server_states: &HashMap<String, ServerState>,
    cs: &crate::vault::content_store::ContentStore,
    sender: &str,
    sid: &str,
    cid: &str,
    si: u16,
    local_peer: &str,
    incoming_bytes: u64,
    // An answer we asked for, to wait beside a held copy an unproven pin contradicts.
    staged: bool,
    // A shard a download of ours waits for: it opens a file here and is not held for others,
    // so no pledge weighs it (`release_pulled` drops it after).
    for_us: bool,
) -> Option<&'static str> {
    if !crate::vault::content_store::is_content_id(cid) {
        return Some("not a content id");
    }
    let Some(state) = server_states.get(sid).filter(|s| s.is_member(sender)) else {
        return Some("not a member of the server");
    };
    if !staged && cs.has_shard(&crate::vault::content_store::shard_key(cid, si)).unwrap_or(true) {
        return Some("that shard is already held");
    }
    let used = cs.total_storage_used(sid).unwrap_or(0);
    if !for_us && pledge_refused(state.get_storage_pledge(local_peer), used, incoming_bytes) {
        return Some("our storage pledge for the server is full");
    }
    None
}

/// Whether `incoming` more bytes would take a server's vault on our disk past our
/// pledge for it (0 pledges no limit).
pub(crate) fn pledge_refused(pledge: u64, used: u64, incoming: u64) -> bool {
    pledge > 0 && used.saturating_add(incoming) > pledge
}

/// Our storage pledge for `sid`, snapshotted into a shard stream when it registers.
pub(crate) fn our_pledge(server_states: &HashMap<String, ServerState>, sid: &str, local_peer: &str) -> u64 {
    server_states.get(sid).map_or(0, |state| state.get_storage_pledge(local_peer))
}

/// A device asked for a shard, or streaming it to us, since `at`, and how long before it
/// counts as silent.
struct Waited {
    device: String,
    at: std::time::Instant,
    patience: std::time::Duration,
    /// Of a stream: its wire id, the most bytes it may carry, and how many came.
    stream: String,
    len: u64,
    came: u64,
}

impl Waited {
    fn over(&self) -> bool {
        self.at.elapsed() >= self.patience
    }
}

/// Why a device is not asked again before the person asks anew.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Passed {
    Lacks,
    Silent,
}

/// Our shard pulls: the device asked for each shard we have not heard back on ("cid:si"),
/// and per content id what its downloads learned.
#[derive(Default)]
pub(crate) struct ShardAsks {
    asks: HashMap<String, Waited>,
    pulls: HashMap<String, PullBook>,
    /// Content ids whose asked holder said it lacks its shard: their downloads ask the
    /// next holder at the next sweep (`quiet_pulls`).
    lacking: std::collections::HashSet<String>,
    /// Shards whose holder answered and whose bytes are on their way ("cid:si" -> the
    /// holder device and when the answer came): in flight, never asked of anyone else
    /// meanwhile, until the stream lands or is refused (`settle_streams`) or the wait ends.
    streaming: HashMap<String, Waited>,
    /// Streams that ended since the last sweep ("cid:si" -> device): their downloads look
    /// for what is still missing.
    ended: HashMap<String, String>,
    /// The other side: shards of our own files made again for members who ask.
    pub(crate) remade: RemadeShards,
    /// The other side too: asks for whole files, past their asker's share.
    pub(crate) files: super::file_serves::WaitingFileAsks,
    /// Cards whose missing manifest a press asked members for (`ask_card_manifests`).
    card_asks: HashMap<String, CardAsk>,
    /// Presses waiting for an ask's answer to hand their card a manifest (file id ->
    /// the press's reply, when it was parked): the sweep pulls by it (`due_presses`).
    presses: HashMap<String, (tokio::sync::oneshot::Sender<super::VaultCardPress>, std::time::Instant)>,
}

/// The members a card's presses asked for its missing manifest, and when the last ask went.
struct CardAsk {
    asked: std::collections::HashSet<String>,
    at: std::time::Instant,
}

/// One content id's pulls: the holders that answered with a wrong shard, the holders
/// passed over (silent, or without the shard; by device, as another device of an author may
/// have the file) since the person last asked, and the fresh pulls its rebuilds made on
/// their own since then.
struct PullBook {
    refuted: std::collections::HashSet<String>,
    passed: HashMap<String, Passed>,
    /// Shard indices our pulls asked for: the only copies a failed rebuild by a handed
    /// manifest (which pins nothing) may delete.
    asked: std::collections::HashSet<u16>,
    repulls: u8,
    /// Of the running download, for its progress: shards held, and needed.
    have: usize,
    need: usize,
    /// The server of the download that runs, "" once it ended and was looked at.
    running: String,
    at: std::time::Instant,
}

/// How long a download waits for a holder's answer before it asks the next one (the
/// ask stays one per shard: the late answer is refused). The answer comes before the
/// shard's bytes, so a slow stream never counts as silence. Shortened under `cfg(test)`.
pub(crate) const SHARD_SILENT_AFTER: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 8 });

/// How long an answered shard pull counts as in flight with no new bytes coming: past it a
/// stream that died is asked again. Shortened under `cfg(test)`.
pub(crate) const SHARD_STREAM_WAIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 20 } else { 120 });

/// How long the author's device has to answer: it makes the shard again from the whole file
/// first, and may be doing so for others. Shortened under `cfg(test)`.
const AUTHOR_SILENT_AFTER: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 4 } else { 30 });

/// How long an ask or a stream of a device that left every room still counts.
const GONE_AFTER: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 2 } else { 15 });

/// Outstanding shard pulls (and content ids with a pull book) kept at once; the oldest
/// goes first.
const MAX_SHARD_ASKS: usize = 512;

/// How long a shard pull waits for its answer.
const SHARD_ASK_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// Fresh pulls a download makes on its own after its shards fail their manifest.
const MAX_VAULT_REPULLS: u8 = 3;

type AskedShardStreams = HashMap<String, (String, u64, std::time::Instant)>;

/// What each shard pull of ours expects back, by the stream id its answer rides: the
/// holder device asked and the most bytes its stream may declare. Process-wide, as
/// Dart's data channel lane judges shard streams too; an entry only ever holds a stream
/// from that holder to the size of that very shard, so it needs no expiry.
fn asked_shard_streams() -> std::sync::MutexGuard<'static, AskedShardStreams> {
    static BOOK: std::sync::LazyLock<std::sync::Mutex<AskedShardStreams>> = std::sync::LazyLock::new(Default::default);
    BOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The most bytes shard stream `id` from device `from` may declare: the shard our pull
/// of it expects, else the shard send limit (HOL-SEC-270).
pub(crate) fn shard_stream_ceiling(id: &str, from: &str) -> u64 {
    let most = super::file_handler::SHARD_STREAM_MAX;
    asked_shard_streams()
        .get(id)
        .filter(|(holder, _, _)| holder == from)
        .map_or(most, |(_, len, _)| (*len).min(most))
}

/// Record that `device` was asked for shard `si` of `cid` by our device `us`, and, when
/// we hold its `manifest`, the size its answer may carry on either stream lane.
pub(crate) fn stamp_shard_ask(
    asks: &mut ShardAsks,
    cid: &str,
    si: u16,
    device: &str,
    us: &str,
    manifest: Option<&crate::vault::pipeline::VaultManifest>,
) {
    if let Some(manifest) = manifest {
        let mut book = asked_shard_streams();
        let now = std::time::Instant::now();
        book.insert(shard_stream_id(cid, si, device, us), (device.to_string(), manifest.shard_len_bound(si), now));
        while book.len() > MAX_SHARD_ASKS {
            let Some(oldest) = book.iter().min_by_key(|(_, (_, _, at))| *at).map(|(id, _)| id.clone()) else { break };
            book.remove(&oldest);
        }
    }
    let asks = &mut asks.asks;
    asks.retain(|_, ask| ask.at.elapsed() < SHARD_ASK_TTL);
    asks.insert(format!("{cid}:{si}"), Waited {
        device: device.to_string(),
        at: std::time::Instant::now(),
        patience: SHARD_SILENT_AFTER,
        stream: String::new(),
        len: 0,
        came: 0,
    });
    while asks.len() > MAX_SHARD_ASKS {
        let Some(oldest) = asks.iter().min_by_key(|(_, ask)| ask.at).map(|(key, _)| key.clone()) else { break };
        asks.remove(&oldest);
    }
}

/// Whether a download of ours waits for shards of `cid`.
pub(crate) fn downloading(asks: &ShardAsks, cid: &str) -> bool {
    asks.pulls.get(cid).is_some_and(|book| !book.running.is_empty())
}

/// Shard `si` of `cid` was asked of the file's author.
fn wait_longer_for(asks: &mut ShardAsks, cid: &str, si: u16) {
    if let Some(ask) = asks.asks.get_mut(&format!("{cid}:{si}")) {
        ask.patience = AUTHOR_SILENT_AFTER;
    }
}

/// Whether a ShardResponse from `device` answers a pull of ours, consuming the ask:
/// one answer per ask, only from the device asked, and only while it is fresh.
pub(crate) fn take_shard_ask(asks: &mut ShardAsks, cid: &str, si: u16, device: &str) -> bool {
    let key = format!("{cid}:{si}");
    match asks.asks.get(&key) {
        Some(ask) if ask.device == device => {
            let fresh = ask.at.elapsed() < SHARD_ASK_TTL;
            asks.asks.remove(&key);
            fresh
        }
        _ => false,
    }
}

fn pull_book<'a>(asks: &'a mut ShardAsks, cid: &str) -> &'a mut PullBook {
    if !asks.pulls.contains_key(cid)
        && asks.pulls.len() >= MAX_SHARD_ASKS
        && let Some(stalest) = asks.pulls.iter().min_by_key(|(_, book)| book.at).map(|(key, _)| key.clone())
    {
        asks.pulls.remove(&stalest);
    }
    let book = asks.pulls.entry(cid.to_string()).or_insert_with(|| PullBook {
        refuted: Default::default(),
        passed: Default::default(),
        asked: Default::default(),
        repulls: 0,
        have: 0,
        need: 0,
        running: String::new(),
        at: std::time::Instant::now(),
    });
    book.at = std::time::Instant::now();
    book
}

/// Never ask `holder` (a device; its identity is kept) for shards of `cid` again: it
/// answered with bytes that are not the shard.
pub(crate) fn refute_holder(asks: &mut ShardAsks, cid: &str, holder: &str) {
    let who = super::resolver::resolve(holder);
    asks.streaming.retain(|key, s| {
        !(key.rsplit_once(':').is_some_and(|(c, _)| c == cid) && super::resolver::resolve(&s.device) == who)
    });
    pull_book(asks, cid).refuted.insert(who);
}

/// Whether `holder` once answered a pull of `cid` with bytes that are not the shard, or
/// was passed over since the person last asked.
pub(crate) fn holder_refuted(asks: &ShardAsks, cid: &str, holder: &str) -> bool {
    let who = super::resolver::resolve(holder);
    asks.pulls.get(cid).is_some_and(|book| {
        book.refuted.contains(&who) || book.passed.keys().any(|dev| super::resolver::resolve(dev) == who)
    })
}

/// Holder `device`, asked for a shard of `cid`, answered that it lacks it: its download
/// asks the next holder.
pub(crate) fn holder_lacks_shard(asks: &mut ShardAsks, cid: &str, device: &str) {
    pull_book(asks, cid).passed.insert(device.to_string(), Passed::Lacks);
    if asks.lacking.len() < MAX_SHARD_ASKS {
        asks.lacking.insert(cid.to_string());
    }
}

/// Whether a pull of shard `si` of `cid` waits for its answer and has not gone silent, or
/// was answered and its bytes are still on their way.
fn ask_in_flight(asks: &ShardAsks, cid: &str, si: u16) -> bool {
    let key = format!("{cid}:{si}");
    asks.asks.get(&key).is_some_and(|ask| !ask.over()) || asks.streaming.get(&key).is_some_and(|s| !s.over())
}

/// Holder `device`, asked for shard `si` of `cid`, answered and streams its bytes to our
/// device `us`: one holder per shard at a time, so nobody else is asked for it meanwhile.
pub(crate) fn note_shard_streaming(asks: &mut ShardAsks, cid: &str, si: u16, device: &str, us: &str) {
    let stream = shard_stream_id(cid, si, device, us);
    let len = shard_stream_ceiling(&stream, device);
    let streaming = &mut asks.streaming;
    streaming.insert(format!("{cid}:{si}"), Waited {
        device: device.to_string(),
        at: std::time::Instant::now(),
        patience: SHARD_STREAM_WAIT,
        stream,
        len,
        came: 0,
    });
    while streaming.len() > MAX_SHARD_ASKS {
        let Some(oldest) = streaming.iter().min_by_key(|(_, s)| s.at).map(|(key, _)| key.clone()) else { break };
        streaming.remove(&oldest);
    }
}

/// Forget the streaming marks whose stream is no longer awaited: every completion of a
/// shard stream (stored, refused or dropped, on either lane) removes its registration
/// first. Their downloads look again at the next sweep: a shard that never landed would
/// else be waited for with nobody asked.
pub(crate) fn settle_streams(asks: &mut ShardAsks, pending_shard_streams: &HashMap<String, PendingShardStream>) {
    let ended = &mut asks.ended;
    asks.streaming.retain(|key, s| {
        let runs = pending_shard_streams.get(key).is_some_and(|p| p.asked && p.sender == s.device);
        if !runs && ended.len() < MAX_SHARD_ASKS {
            ended.insert(key.clone(), s.device.clone());
        }
        runs
    });
}

/// `came` bytes of stream `id` are here: a slow stream that still moves is never given up.
pub(crate) fn note_stream_bytes(asks: &mut ShardAsks, id: &str, came: u64) {
    if let Some(s) = asks.streaming.values_mut().find(|s| s.stream == id && came > s.came) {
        s.came = came;
        s.at = std::time::Instant::now();
    }
}

/// How far each pending download is, as (server, content, share of its shards), from the
/// shards held and the bytes of those on their way.
pub(crate) fn downloads_under_way(
    asks: &ShardAsks,
    pending_vault_downloads: &HashMap<String, (String, usize, usize)>,
) -> Vec<(String, String, f32)> {
    pending_vault_downloads
        .iter()
        .filter_map(|(cid, (sid, _, _))| {
            let book = asks.pulls.get(cid).filter(|book| book.need > 0)?;
            let coming: f32 = asks
                .streaming
                .iter()
                .filter(|(key, s)| s.came > 0 && s.len > 0 && key.rsplit_once(':').is_some_and(|(c, _)| c == cid))
                .map(|(_, s)| (s.came as f32 / s.len as f32).min(1.0))
                .sum();
            (coming > 0.0).then(|| (sid.clone(), cid.clone(), ((book.have as f32 + coming) / book.need as f32).min(1.0)))
        })
        .collect()
}

/// Whoever we wait for that is in no room of ours any more counts as silent soon.
pub(crate) fn stop_waiting_for_the_gone(
    asks: &mut ShardAsks,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) {
    for waited in asks.asks.values_mut().chain(asks.streaming.values_mut()) {
        if waited.patience > GONE_AFTER && !ws_room_peers.values().any(|peers| peers.contains(&waited.device)) {
            waited.patience = GONE_AFTER;
        }
    }
}

/// The person stopped waiting for card `file_id`: its download asks nobody any more. What
/// already streams lands unused (`release_pulled`).
pub(crate) fn stop_download(
    asks: &mut ShardAsks,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    file_id: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if let Some((reply, _)) = asks.presses.remove(file_id) {
        answer_press(Some(reply), super::VaultCardPress::NotVaulted);
    }
    let named = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|store| store.get_file_metadata(file_id).ok().flatten().and_then(|card| card_content_id(&store, &card)));
    let heard = heard_pulls().iter().find(|(_, (pull, _))| pull.fid == file_id).map(|(cid, _)| cid.clone());
    for cid in named.into_iter().chain(heard) {
        if pending_vault_downloads.remove(&cid).is_some() {
            hollow_log!("[HOLLOW-VAULT] Download of {cid} stopped by the person");
        }
        asks.asks.retain(|key, _| key.rsplit_once(':').is_none_or(|(c, _)| c != cid));
        asks.lacking.remove(&cid);
    }
}

/// A holder whose stream ended with its shard still missing from `pull` is passed over:
/// asked again it would stream the same bytes into the same refusal.
fn pass_over_unlanded(asks: &mut ShardAsks, cid: &str, pull: &ShardsToPull) {
    for (si, _) in &pull.missing {
        if let Some(device) = asks.ended.remove(&format!("{cid}:{si}")) {
            pull_book(asks, cid).passed.insert(device, Passed::Silent);
        }
    }
    asks.ended.retain(|key, _| key.rsplit_once(':').is_none_or(|(c, _)| c != cid));
}

/// The pending downloads to walk on, as (server, content): each holder that stayed
/// silent past [`SHARD_SILENT_AFTER`], whose stream never landed within
/// [`SHARD_STREAM_WAIT`], or that said it lacks the shard is passed over, its ask or mark
/// dropped, so only one holder is ever asked for a shard at a time.
pub(crate) fn quiet_pulls(
    asks: &mut ShardAsks,
    pending_vault_downloads: &HashMap<String, (String, usize, usize)>,
) -> Vec<(String, String)> {
    let silent: Vec<(String, String, String)> = asks
        .asks
        .iter()
        .filter(|(_, ask)| ask.over())
        .filter_map(|(key, ask)| {
            let (cid, _) = key.rsplit_once(':')?;
            pending_vault_downloads.contains_key(cid).then(|| (key.clone(), cid.to_string(), ask.device.clone()))
        })
        .collect();
    let stalled: Vec<(String, String, String)> = asks
        .streaming
        .iter()
        .filter(|(_, s)| s.over())
        .filter_map(|(key, s)| {
            let (cid, _) = key.rsplit_once(':')?;
            Some((key.clone(), cid.to_string(), s.device.clone()))
        })
        .collect();
    let mut due: Vec<String> = std::mem::take(&mut asks.lacking).into_iter().collect();
    asks.ended.retain(|key, _| key.rsplit_once(':').is_some_and(|(cid, _)| pending_vault_downloads.contains_key(cid)));
    due.extend(asks.ended.keys().filter_map(|key| key.rsplit_once(':').map(|(cid, _)| cid.to_string())));
    for (key, cid, device) in stalled {
        asks.streaming.remove(&key);
        if !pending_vault_downloads.contains_key(&cid) {
            continue;
        }
        hollow_log!("[HOLLOW-VAULT] {device}'s stream of a shard of {cid} never landed: asking the next holder");
        pull_book(asks, &cid).passed.insert(device, Passed::Silent);
        due.push(cid);
    }
    for (key, cid, device) in silent {
        asks.asks.remove(&key);
        hollow_log!("[HOLLOW-VAULT] {device} never answered for a shard of {cid}: asking the next holder");
        pull_book(asks, &cid).passed.insert(device, Passed::Silent);
        due.push(cid);
    }
    due.sort();
    due.dedup();
    due.into_iter()
        .filter_map(|cid| pending_vault_downloads.get(&cid).map(|(sid, _, _)| (sid.clone(), cid)))
        .collect()
}

/// The person asked for `cid` again: a fresh budget of pulls, and every holder passed
/// over is asked again.
fn person_asked_again(asks: &mut ShardAsks, cid: &str) {
    if let Some(book) = asks.pulls.get_mut(cid) {
        book.repulls = 0;
        book.passed.clear();
    }
}

/// The member card `fid`'s press asks next for its manifest, from `ranked` (masters who
/// may serve the channel, the card's author first, then by standing), counting the ask:
/// each press the next one not yet asked, round again once all were; never twice within
/// [`CARD_ASK_GAP`] (a double tap). At most [`MAX_SHARD_ASKS`] cards and
/// [`MAX_CARD_ASKED`] members per card are remembered.
fn next_card_asker(asks: &mut ShardAsks, fid: &str, ranked: &[String]) -> Option<String> {
    let now = std::time::Instant::now();
    asks.card_asks.retain(|_, ask| now.duration_since(ask.at) < CARD_ASK_FORGET);
    if asks.card_asks.get(fid).is_some_and(|ask| now.duration_since(ask.at) < CARD_ASK_GAP) {
        return None;
    }
    if !asks.card_asks.contains_key(fid)
        && asks.card_asks.len() >= MAX_SHARD_ASKS
        && let Some(stalest) = asks.card_asks.iter().min_by_key(|(_, ask)| ask.at).map(|(key, _)| key.clone())
    {
        asks.card_asks.remove(&stalest);
    }
    let ask = asks.card_asks.entry(fid.to_string()).or_insert_with(|| CardAsk { asked: Default::default(), at: now });
    let mut next = ranked.iter().find(|m| !ask.asked.contains(*m));
    if next.is_none() || ask.asked.len() >= MAX_CARD_ASKED {
        ask.asked.clear();
        next = ranked.first();
    }
    let next = next?.clone();
    ask.asked.insert(next.clone());
    ask.at = now;
    Some(next)
}

/// Whether a download of `cid` may make one more fresh pull on its own, counting it.
pub(crate) fn take_repull(asks: &mut ShardAsks, cid: &str) -> bool {
    let book = pull_book(asks, cid);
    book.repulls = book.repulls.saturating_add(1);
    book.repulls <= MAX_VAULT_REPULLS
}

/// Why `bytes` may not be stored as shard `si` of `cid`, `None` when they may: once we
/// hold the manifest, a shard must be the one it names, since a held shard is never
/// replaced and a wrong first copy would refuse the real one. An unasked copy that comes
/// while we pull the content (`pulling`) lands only as the bytes its manifest pins: held,
/// it would refuse the answer we asked for.
pub(crate) fn shard_bytes_refused(
    cs: &crate::vault::content_store::ContentStore,
    cid: &str,
    si: u16,
    bytes: &[u8],
    pulling: bool,
) -> Option<&'static str> {
    // A card's candidate being pulled judges its shards, never the pins of a manifest
    // another creator sent first (wrong ones would refuse every real shard).
    let manifest = download_manifest(cs, cid).ok().flatten().map(|(manifest, _)| manifest);
    if manifest.as_ref().is_some_and(|m| bytes.len() as u64 > m.shard_len_bound(si)) {
        return Some("larger than the shard its manifest names");
    }
    match manifest.as_ref().and_then(|m| m.shard_hash(si)) {
        Some(expected) => {
            (crate::vault::content_store::content_id(bytes) != expected).then_some("not the shard its manifest names")
        }
        None => pulling.then_some("an unasked copy its manifest does not pin, while we pull the content"),
    }
}

/// Whether a pull of ours for any shard of `cid` waits for its answer.
pub(crate) fn pull_waiting(asks: &ShardAsks, cid: &str) -> bool {
    asks.asks.iter().any(|(key, ask)| {
        key.strip_prefix(cid).is_some_and(|rest| rest.starts_with(':')) && ask.at.elapsed() < SHARD_ASK_TTL
    })
}

/// The shards of `manifest`'s content we hold, by index, and how many copies were
/// deleted for no longer being the bytes we stored or, replicated, for not being the
/// content. An erasure pin is its manifest's sender's word until a rebuild proves it
/// (`settle_proven`): a copy it contradicts stays, unused, and the answer we asked for
/// in its place (staged beside it) stands in. A held shard is never replaced, so a
/// wrong copy would refuse the real one forever.
pub(crate) fn gather_vault_shards(
    cs: &crate::vault::content_store::ContentStore,
    manifest: &crate::vault::pipeline::VaultManifest,
) -> (Vec<Option<Vec<u8>>>, usize) {
    let n = (manifest.k as usize + manifest.m as usize).max(1);
    let replicated = manifest.k == 0 && manifest.m == 0;
    let mut packed: Vec<Option<Vec<u8>>> = vec![None; n];
    let mut dropped = 0;
    for (si, slot) in packed.iter_mut().enumerate() {
        let si = si as u16;
        // The key is global: a copy planted under another server blocks this one too.
        let key = crate::vault::content_store::shard_key(&manifest.content_id, si);
        let Ok(Some(record)) = cs.get_shard_record(&key) else { continue };
        let pin = manifest.shard_hash(si);
        let bytes = cs.read_shard_unchecked(&record.server_id, &key).ok();
        let hash = bytes.as_deref().map(crate::vault::content_store::content_id);
        if hash.as_deref() != Some(record.data_hash.as_str()) || (replicated && hash.as_deref() != pin) {
            hollow_log!("[HOLLOW-SECURITY] Deleted shard {si} of {}: not the shard its manifest names", manifest.content_id);
            let _ = cs.delete_shard(&record.server_id, &key);
            dropped += 1;
            continue;
        }
        *slot = match pin {
            Some(pin) if hash.as_deref() != Some(pin) => cs
                .staged_shard(&manifest.content_id, si)
                .filter(|staged| crate::vault::content_store::content_id(staged) == pin),
            _ => bytes,
        };
    }
    (packed, dropped)
}

/// Whether the copy we hold of shard `si` of `cid` is one the erasure pin of the
/// manifest a download goes by contradicts, while no rebuild proved that pin: the
/// answer we asked for then waits beside it (`stage_shard`) instead of being refused as
/// already held. Reads no shard bytes.
pub(crate) fn slot_contested(cs: &crate::vault::content_store::ContentStore, cid: &str, si: u16) -> bool {
    let Ok(Some((manifest, _))) = download_manifest(cs, cid) else { return false };
    manifest.k > 0
        && manifest.shard_hash(si).is_some_and(|pin| {
            cs.get_shard_record(&crate::vault::content_store::shard_key(cid, si))
                .ok()
                .flatten()
                .is_some_and(|record| record.data_hash != pin)
        })
}

/// Whether a rebuild of `manifest`'s content may use shard `si`: a copy its pin does
/// not contradict, or the answer staged beside one it does. Reads no shard bytes.
fn slot_usable(cs: &crate::vault::content_store::ContentStore, manifest: &crate::vault::pipeline::VaultManifest, si: u16) -> bool {
    let key = crate::vault::content_store::shard_key(&manifest.content_id, si);
    match (cs.get_shard_record(&key).ok().flatten(), manifest.shard_hash(si).filter(|_| manifest.k > 0)) {
        (Some(record), Some(pin)) if record.data_hash != pin => cs.has_staged(&manifest.content_id, si),
        (held, _) => held.is_some(),
    }
}

/// After a rebuild proved `manifest` (its shards rebuilt the content id from
/// `ciphertext` and the card took the file), put right what we hold of that content:
/// a copy that is not its shard goes and the true shard takes its place, an answer
/// staged beside one becomes the held copy, and the manifest's own pins become the
/// true ones. A copy that is a shard of this content under another split stays: the
/// manifest is not its to judge.
pub(crate) fn settle_proven(
    cs: &crate::vault::content_store::ContentStore,
    manifest: &crate::vault::pipeline::VaultManifest,
    ciphertext: &[u8],
) {
    let cid = &manifest.content_id;
    let n = (manifest.k as usize + manifest.m as usize).max(1);
    let truth = if manifest.k == 0 && manifest.m == 0 {
        Ok(vec![ciphertext.to_vec()])
    } else {
        crate::vault::erasure::encode(ciphertext, manifest.k as usize, manifest.m as usize, cid)
    };
    let Ok(truth) = truth.map_err(|e| hollow_log!("[HOLLOW-VAULT] Could not split {cid} again to settle its copies: {e}")) else {
        cs.drop_staged(cid, n);
        return;
    };
    let pins: Vec<String> = truth.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
    let home = cs.manifest_home(cid).ok().flatten();
    if manifest.k > 0
        && !manifest.shard_hashes.is_empty()
        && manifest.shard_hashes != pins
        && let Some((sid, chid, _)) = &home
        && cs.load_manifest(cid).ok().flatten().is_some_and(|held| held.shard_hashes == manifest.shard_hashes)
    {
        let mut proven = manifest.clone();
        proven.shard_hashes = pins.clone();
        let _ = cs.save_manifest(sid, chid, &proven);
        hollow_log!("[HOLLOW-SECURITY] The manifest of {cid} pinned shards its content does not split into: pins replaced by the proven ones");
    }
    let mut splits = Vec::new();
    let (mut replaced, mut kept) = (0, 0);
    for (si, shard) in truth.iter().enumerate() {
        let si = si as u16;
        let key = crate::vault::content_store::shard_key(cid, si);
        let (server, k, m, total, tier) = match cs.get_shard_record(&key).ok().flatten() {
            Some(record) if record.data_hash == pins[si as usize] => continue,
            Some(record) => {
                let held = cs.read_shard_unchecked(&record.server_id, &key).unwrap_or_default();
                if shard_of_another_split(manifest, ciphertext, si, &held, &mut splits) {
                    continue;
                }
                let _ = cs.delete_shard(&record.server_id, &key);
                (record.server_id, record.k, record.m, record.total_data_size, record.storage_tier)
            }
            None if cs.has_staged(cid, si) => match &home {
                Some((sid, _, _)) => (sid.clone(), manifest.k, manifest.m, manifest.original_size, crate::vault::content_store::StorageTier::Standard),
                None => continue,
            },
            None => continue,
        };
        if cs.store_shard(&server, cid, si, k, m, total, tier, shard).is_ok() {
            if cs.has_staged(cid, si) { kept += 1 } else { replaced += 1 }
        }
    }
    cs.drop_staged(cid, n);
    if replaced + kept > 0 {
        hollow_log!("[HOLLOW-SECURITY] Settled {cid} once a rebuild proved it: {replaced} wrong copy(ies) replaced by the true shard, {kept} staged answer(s) kept");
    }
}

/// Splits of one content tried by `shard_of_another_split`: (k, m) and its shards.
type Splits = Vec<((u16, u16), Vec<Vec<u8>>)>;

/// Whether `held`, at index `si`, is a shard of the content in `ciphertext` under a split
/// other than `manifest`'s (as its own header names it). `splits` caches the splits
/// tried; past two, a copy is kept unjudged rather than split again.
fn shard_of_another_split(
    manifest: &crate::vault::pipeline::VaultManifest,
    ciphertext: &[u8],
    si: u16,
    held: &[u8],
    splits: &mut Splits,
) -> bool {
    let Ok((meta, _)) = crate::vault::erasure::unpack_shard(held) else { return false };
    let split = (meta.k, meta.m);
    let other = crate::vault::pipeline::VaultManifest { k: meta.k, m: meta.m, shard_count: meta.k.saturating_add(meta.m), shard_hashes: Vec::new(), ..manifest.clone() };
    if split == (manifest.k, manifest.m) || meta.shard_index != si || meta.m == 0 || other.shape_refused().is_some() {
        return false;
    }
    if !splits.iter().any(|(s, _)| *s == split) {
        if splits.len() >= 2 {
            return true;
        }
        let shards = crate::vault::erasure::encode(ciphertext, meta.k as usize, meta.m as usize, &manifest.content_id).unwrap_or_default();
        splits.push((split, shards));
    }
    splits.iter().find(|(s, _)| *s == split).and_then(|(_, shards)| shards.get(si as usize)).is_some_and(|shard| shard.as_slice() == held)
}

/// Whether `held` names itself a shard of another split or index than `manifest`'s:
/// such a copy is not the one a failed rebuild by `manifest` can blame.
fn names_another_split(manifest: &crate::vault::pipeline::VaultManifest, si: u16, held: &[u8]) -> bool {
    crate::vault::erasure::unpack_shard(held).is_ok_and(|(meta, _)| (meta.k, meta.m, meta.shard_index) != (manifest.k, manifest.m, si))
}

/// Whether `packed` holds a copy `manifest` pins no hash for, so a failed rebuild may be
/// that copy's fault.
pub(crate) fn holds_unpinned(manifest: &crate::vault::pipeline::VaultManifest, packed: &[Option<Vec<u8>>]) -> bool {
    packed.iter().enumerate().any(|(si, copy)| copy.is_some() && manifest.shard_hash(si as u16).is_none())
}

/// After the shards in `packed` failed to rebuild `manifest`'s content, delete those the
/// manifest pins no hash for and return how many: one of them is bad and nothing tells
/// which, so they are pulled again. A copy at an index in `ours` stays: we hold it as a
/// placement, and other members pull it from us; with `only`, so does any other index.
/// So does a copy that names another split: the manifest's geometry, not it, is at odds.
pub(crate) fn drop_unpinned_shards(
    cs: &crate::vault::content_store::ContentStore,
    manifest: &crate::vault::pipeline::VaultManifest,
    packed: &[Option<Vec<u8>>],
    ours: &std::collections::HashSet<u16>,
    only: Option<&std::collections::HashSet<u16>>,
) -> usize {
    let mut dropped = 0;
    for si in (0..packed.len()).filter(|si| packed[*si].is_some()) {
        if manifest.shard_hash(si as u16).is_some()
            || ours.contains(&(si as u16))
            || only.is_some_and(|only| !only.contains(&(si as u16)))
            || packed[si].as_deref().is_some_and(|held| names_another_split(manifest, si as u16, held))
        {
            continue;
        }
        let key = crate::vault::content_store::shard_key(&manifest.content_id, si as u16);
        if let Ok(Some(record)) = cs.get_shard_record(&key)
            && cs.delete_shard(&record.server_id, &key).is_ok()
        {
            dropped += 1;
        }
    }
    if dropped > 0 {
        hollow_log!("[HOLLOW-SECURITY] Deleted {dropped} shard(s) of {} its manifest cannot vouch for after a failed rebuild", manifest.content_id);
    }
    dropped
}

/// The temp in `dir` a shard send over a data channel streams from: its transfer's own,
/// named by the stream id, whose alphanumerics alone reach the name.
pub(crate) fn shard_send_temp(dir: &std::path::Path, stream_id: &str) -> std::path::PathBuf {
    let name: String = stream_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(64).collect();
    dir.join(format!(".stream_shard_{name}.tmp"))
}

/// The wire id of the stream carrying shard `si` of `cid` from device `from` to device
/// `to`. A content id fills the 64-byte id field by itself, and both lanes key their
/// sends, temps and receive streams by this id, so every transfer needs its own: one
/// holder streams shards of a file to several devices, several holders to one device.
pub(crate) fn shard_stream_id(cid: &str, si: u16, from: &str, to: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"hollow-shard-stream1");
    for part in [cid, from, to] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    h.update(si.to_be_bytes());
    hex::encode(h.finalize())
}

/// Stream shard `si` of `of` (server, content id) from our device `us` to device `to`, under
/// its own stream id, ranked among our relay streams as `rank`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_shard(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut super::file_handler::WebrtcSends,
    event_tx: &mpsc::Sender<NetworkEvent>,
    us: &str,
    to: &str,
    of: (&str, &str),
    si: u16,
    bytes: &[u8],
    rank: super::ws_stream_transfer::RelayRank,
) {
    super::file_handler::stream_to_peer_bytes(
        ws_cmd_tx, us, ws_room_peers, webrtc_peers, pending_webrtc_sends, event_tx,
        to, &super::ws_stream_transfer::StreamKind::Shard { shard_index: si },
        &shard_stream_id(of.1, si, us, to), of, bytes, rank,
    ).await;
}

/// Whether we know posts of vault content `cid` in `sid` and every one is deleted: the posts
/// of the cards linked to it, of its video posters and of the cards a candidate names it for,
/// and the post its manifest names (a card stays unlinked when its manifest came first, or
/// until a download proves its candidate). What cannot be read counts as deleted.
fn only_deleted_posts(
    store: &crate::storage::MessageStore,
    cs: &crate::vault::content_store::ContentStore,
    sid: &str,
    cid: &str,
) -> bool {
    let known = || -> Result<(Vec<crate::storage::StoredFile>, Option<String>), String> {
        let mut cards = store.files_with_content_id(cid)?;
        cards.extend(store.posters_of_content(cid)?);
        for fid in cs.cards_heard_for(cid)? {
            cards.extend(store.get_file_metadata(&fid)?);
        }
        cards.retain(|card| card.context_type == "channel" && card.context_id.split_once(':').is_some_and(|(home, _)| home == sid));
        Ok((cards, cs.load_manifest(cid)?.map(|m| m.message_id).filter(|mid| !mid.is_empty())))
    };
    let Ok((cards, named)) = known() else { return true };
    (!cards.is_empty() || named.is_some())
        && cards.iter().all(|card| super::file_handler::message_deleted(store, card))
        && named.is_none_or(|mid| super::file_handler::post_deleted(store, &mid))
}

/// Why `requester` may not pull a shard of `cid` in `sid`, `None` when it may. When
/// we hold the manifest, serving follows the channel the file was posted in. A file whose
/// every post is deleted goes only to other devices of our identity `us`. A refused server is
/// asked about here: a shard's stream names none, so the sealing stage would let it leave
/// through another room we share.
pub(crate) fn shard_serve_refused(
    server_states: &HashMap<String, ServerState>,
    cs: &crate::vault::content_store::ContentStore,
    store: &crate::storage::MessageStore,
    requester: &str,
    us: &str,
    sid: &str,
    cid: &str,
) -> Option<&'static str> {
    let Some(state) = server_states.get(sid).filter(|s| s.is_member(requester)) else {
        return Some("not a member of the server");
    };
    if super::blocklist::is_blocked(requester) {
        return Some("blocked");
    }
    if super::relay_denial::denied(sid) {
        return Some("the relay does not carry its server");
    }
    match cs.manifest_home(cid) {
        Ok(Some((home, _, _))) if home != sid => Some("the content belongs to another server"),
        Ok(Some((_, channel_id, _)))
            if !super::crypto_handler::channel_readable_by(state, requester, &channel_id) =>
        {
            Some("cannot read the channel the file was posted in")
        }
        _ if !super::resolver::same_identity(requester, us) && only_deleted_posts(store, cs, sid, cid) => {
            Some("every post of it is deleted")
        }
        _ => None,
    }
}

// ── Shards of our own files, made again ──────────────────────────────

/// Shard `si` of `cid`, as the device `asker` asked for it in `sid`.
pub(crate) struct ShardWanted {
    pub asker: String,
    pub sid: String,
    pub cid: String,
    pub si: u16,
}

type Split = Result<Vec<Vec<u8>>, &'static str>;

/// Shards we do not hold of files we sent and still keep whole, split again for the members
/// who ask. One file at a time, off the event loop, and only the last one stays in memory.
#[derive(Default)]
pub(crate) struct RemadeShards {
    waiting: std::collections::VecDeque<(ShardWanted, std::time::Instant)>,
    making: Option<(String, tokio::sync::oneshot::Receiver<Split>)>,
    ready: Option<(String, Vec<Vec<u8>>, std::time::Instant)>,
    /// The identity the last split was for: someone else's file goes next.
    last_for: String,
}

/// How long a file split again stays in memory after its last use, and an ask waits.
const REMADE_KEPT: std::time::Duration = std::time::Duration::from_secs(30);
const WANTED_KEPT: std::time::Duration = std::time::Duration::from_secs(60);
/// Asks waiting at once: of one identity, and in all.
const WANTED_PER_ASKER: usize = 8;
const WANTED_MAX: usize = 128;

impl RemadeShards {
    /// Queue `wanted`; past the bound the identity with the most asks gives up its newest.
    fn want(&mut self, wanted: ShardWanted) {
        let who = |w: &ShardWanted| super::resolver::resolve(&w.asker);
        if self.waiting.iter().any(|(w, _)| w.asker == wanted.asker && w.cid == wanted.cid && w.si == wanted.si) {
            return;
        }
        let mut shares: HashMap<String, usize> = HashMap::new();
        for (w, _) in &self.waiting {
            *shares.entry(who(w)).or_default() += 1;
        }
        let ours = shares.get(&who(&wanted)).copied().unwrap_or(0);
        if ours >= WANTED_PER_ASKER {
            return;
        }
        if self.waiting.len() >= WANTED_MAX {
            let Some((heaviest, most)) = shares.into_iter().max_by_key(|(_, n)| *n) else { return };
            if most <= ours + 1 {
                return;
            }
            if let Some(at) = self.waiting.iter().rposition(|(w, _)| who(w) == heaviest) {
                self.waiting.remove(at);
            }
        }
        self.waiting.push_back((wanted, std::time::Instant::now()));
    }

    /// The asks waiting for `cid`, taken out.
    fn take_wanted(&mut self, cid: &str) -> Vec<ShardWanted> {
        let (of_cid, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting).into_iter().partition(|(w, _)| w.cid == cid);
        self.waiting = rest.into();
        of_cid.into_iter().map(|(w, _)| w).collect()
    }

    /// The ask whose file is split next: the oldest of another identity than the last one's.
    fn next(&mut self) -> Option<ShardWanted> {
        let who = |w: &ShardWanted| super::resolver::resolve(&w.asker);
        let at = self.waiting.iter().position(|(w, _)| who(w) != self.last_for).unwrap_or(0);
        let (wanted, _) = self.waiting.remove(at)?;
        self.last_for = who(&wanted);
        Some(wanted)
    }
}

/// Our own copy of a file, for one asker.
#[derive(Debug, PartialEq)]
enum OwnCopy {
    /// Not a file we sent to the vault.
    NotOurs,
    Refused(&'static str),
    Gone,
    Here(std::path::PathBuf),
}

/// Where the whole file our own `card` stands for lies, when it is still here.
fn whole_file_of(store: &crate::storage::MessageStore, card: &crate::storage::StoredFile, cid: &str) -> Option<std::path::PathBuf> {
    match &card.video_thumb {
        Some(video) => (video.cid == cid).then(|| store.kept_video(&card.file_id)).flatten(),
        // Read again: only this read heals a path of a former container.
        None => store.get_file_metadata(&card.file_id).ok().flatten()?.disk_path.map(std::path::PathBuf::from),
    }
    .filter(|path| path.is_file())
}

/// Our own channel cards that name the vault content `cid`.
fn own_cards(store: &crate::storage::MessageStore, cid: &str, us: &str) -> Vec<crate::storage::StoredFile> {
    let mut cards = store.files_with_content_id(cid).unwrap_or_default();
    cards.extend(store.posters_of_content(cid).unwrap_or_default());
    cards.retain(|card| card.context_type == "channel" && super::resolver::same_identity(&card.sender_id, us));
    cards
}

/// The whole file behind vault content `cid` when we sent it and still have it.
pub(crate) fn own_whole_file(store: &crate::storage::MessageStore, cid: &str, us: &str) -> Option<std::path::PathBuf> {
    own_cards(store, cid, us).iter().find_map(|card| whole_file_of(store, card, cid))
}

/// Whether `asker` may have shards made from our own copy of `cid`: the rules of a
/// `FileRequest`, asked of the posts we made of it in `sid`. One post the asker may read is
/// enough, and another it may not read never opens it. A deleted post counts only for our
/// own devices.
fn own_copy_for(
    server_states: &HashMap<String, ServerState>,
    cs: &crate::vault::content_store::ContentStore,
    store: &crate::storage::MessageStore,
    asker: &str,
    us: &str,
    sid: &str,
    cid: &str,
) -> OwnCopy {
    let made_by_us = cs.manifest_home(cid).ok().flatten().is_some_and(|(_, _, creator)| super::resolver::same_identity(&creator, us));
    let cards = if made_by_us { own_cards(store, cid, us) } else { Vec::new() };
    if cards.is_empty() {
        return OwnCopy::NotOurs;
    }
    if super::blocklist::is_blocked(asker) {
        return OwnCopy::Refused("blocked");
    }
    if super::resolver::is_revoked(asker) {
        return OwnCopy::Refused("a removed device");
    }
    if super::relay_denial::denied(sid) {
        return OwnCopy::Refused("the relay does not carry its server");
    }
    let ours = super::resolver::same_identity(asker, us);
    let asker = super::resolver::resolve(asker);
    let Some(state) = server_states.get(sid).filter(|s| s.is_member(&asker)) else {
        return OwnCopy::Refused("not a member of the server");
    };
    let posts: Vec<_> = cards
        .into_iter()
        .filter(|card| {
            card.context_id.split_once(':').is_some_and(|(home, channel_id)| {
                home == sid && super::crypto_handler::channel_readable_by(state, &asker, channel_id)
            })
        })
        .filter(|card| card.expired_at.is_none() && card.hidden_at.is_none())
        .filter(|card| ours || (card.message_id.is_some() && !super::file_handler::message_deleted(store, card)))
        .collect();
    if posts.is_empty() {
        return OwnCopy::Refused("no post of it this member may read");
    }
    posts.iter().find_map(|card| whole_file_of(store, card, cid)).map_or(OwnCopy::Gone, OwnCopy::Here)
}

/// Whether a shard of `cid` in `sid` that began to leave for `to` may not be sent again.
pub(crate) fn shard_repeat_refused(
    server_states: &HashMap<String, ServerState>,
    to: &str,
    us: &str,
    sid: &str,
    cid: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let (Ok(cs), Ok(store)) = (
        crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir),
        crate::storage::MessageStore::lease(db_path, db_passphrase),
    ) else {
        return true;
    };
    !matches!(own_copy_for(server_states, &cs, &store, to, us, sid, cid), OwnCopy::Here(_) | OwnCopy::Gone)
        && shard_serve_refused(server_states, &cs, &store, to, us, sid, cid).is_some()
}

/// The shards of `manifest`'s content, from the whole file at `path`.
fn split_again(path: &std::path::Path, manifest: &crate::vault::pipeline::VaultManifest) -> Split {
    if manifest.shape_refused().is_some() {
        return Err("its record is damaged");
    }
    if super::at_rest::plaintext_len(path).ok() != Some(manifest.original_size) {
        return Err("our copy is not the file we uploaded");
    }
    let plaintext = super::at_rest::read_all(path).map_err(|_| "our copy cannot be read")?;
    let ciphertext = crate::vault::pipeline::encrypt_again(manifest, &plaintext)?;
    if manifest.k == 0 && manifest.m == 0 {
        return Ok(vec![ciphertext]);
    }
    crate::vault::erasure::encode(&ciphertext, manifest.k as usize, manifest.m as usize, &manifest.content_id)
        .map_err(|_| "it cannot be split")
}

/// TEST-ONLY: holds every split back, so a test can change who may read its file meanwhile.
#[cfg(test)]
pub(crate) mod split_hold {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    pub(crate) static ON: AtomicBool = AtomicBool::new(false);
    pub(crate) static HELD: AtomicUsize = AtomicUsize::new(0);
    /// Splits made so far, for a test that asks when one is not worth it.
    pub(crate) static MADE: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn wait() {
        MADE.fetch_add(1, Ordering::SeqCst);
        HELD.fetch_add(1, Ordering::SeqCst);
        while ON.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        HELD.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A member asks for a shard: one we hold leaves as it is, one of a file we sent is made
/// again from our whole copy (`serve_remade`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_shard_request(
    server_states: &HashMap<String, ServerState>,
    asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut super::file_handler::WebrtcSends,
    local_peer: &str,
    us: &str,
    wanted: ShardWanted,
    sk: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let ShardWanted { asker, sid, cid, si } = &wanted;
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let (held, own) = {
        let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return };
        let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
        let own = own_copy_for(server_states, &cs, &store, asker, local_peer, sid, cid);
        let allowed = matches!(own, OwnCopy::Here(_) | OwnCopy::Gone);
        if let Some(reason) = shard_serve_refused(server_states, &cs, &store, asker, local_peer, sid, cid).filter(|_| !allowed) {
            hollow_log!("[HOLLOW-SECURITY] REJECTED ShardRequest for {cid} from {asker}: {reason}");
            return;
        }
        // The key names the file we read, so it must be this shard's own.
        let named = sk == crate::vault::content_store::shard_key(cid, *si);
        (named.then(|| cs.read_shard_unchecked(sid, sk).ok()).flatten(), own)
    };
    if held.is_none() {
        match own {
            OwnCopy::Here(_) => {
                // Judged before the split too: a file is not cut for an answer that cannot leave.
                match shard_admits(us, &wanted, None, webrtc_peers, pending_webrtc_sends) {
                    ShardAdmit::Later => return,
                    ShardAdmit::Coming => {
                        return tell_shard(olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers, &wanted, true).await;
                    }
                    ShardAdmit::Start => {}
                }
                asks.remade.want(wanted);
                return serve_remade(
                    server_states, asks, olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
                    webrtc_peers, pending_webrtc_sends, local_peer, us, db_path, db_passphrase,
                ).await;
            }
            OwnCopy::Refused(reason) => {
                hollow_log!("[HOLLOW-SECURITY] REJECTED ShardRequest for our file {cid} from {asker}: {reason}");
                return;
            }
            OwnCopy::Gone | OwnCopy::NotOurs => {}
        }
    }
    answer_shard(
        olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends,
        us, &wanted, held.as_deref(),
    ).await;
}

/// What an ask for a shard we can give gets.
#[derive(Debug, PartialEq)]
enum ShardAdmit {
    Start,
    /// It already streams to that device, whose last download was stopped: the answer goes
    /// again, the bytes do not.
    Coming,
    /// The relay lane is full, or the asker's share is: silence, and a later ask.
    Later,
}

/// Judges an ask for `len` bytes of a shard (unknown before a split). One share per identity
/// covers both lanes, since a data channel that takes nothing leaves every shard handed to it
/// on our disk. Our own devices are outside it.
fn shard_admits(
    us: &str,
    wanted: &ShardWanted,
    len: Option<u64>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &super::file_handler::WebrtcSends,
) -> ShardAdmit {
    use super::ws_stream_transfer::{relay_stream_admits, RelayAdmit, RelayRank, MAX_RELAY_STREAMS_PER_ASKER, RELAY_STAGED_BYTES};
    let ShardWanted { asker, cid, si, .. } = wanted;
    let len = len.unwrap_or(0);
    let stream_id = shard_stream_id(cid, *si, us, asker);
    match relay_stream_admits(us, asker, &stream_id, RelayRank::Member, len) {
        RelayAdmit::Running => return ShardAdmit::Coming,
        RelayAdmit::Busy if super::file_handler::rides_relay(us, webrtc_peers, pending_webrtc_sends, asker, &stream_id, RelayRank::Member, len) => {
            return ShardAdmit::Later;
        }
        RelayAdmit::Busy | RelayAdmit::Start => {}
    }
    if super::resolver::same_identity(us, asker) {
        return ShardAdmit::Start;
    }
    let share = super::file_serves::share_of(us, asker, &stream_id, true, pending_webrtc_sends);
    if share.sends >= MAX_RELAY_STREAMS_PER_ASKER || (share.sends > 0 && share.bytes.saturating_add(len) > RELAY_STAGED_BYTES) {
        return ShardAdmit::Later;
    }
    ShardAdmit::Start
}

/// Tell `wanted`'s asker whether the shard comes.
async fn tell_shard(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    wanted: &ShardWanted,
    found: bool,
) {
    let resp = MessageEnvelope::ShardResponse {
        sid: wanted.sid.clone(), cid: wanted.cid.clone(), si: wanted.si,
        data: String::new(), chunks: 0, found,
        target: None,
    };
    let json = serde_json::to_string(&resp).unwrap_or_default();
    send_encrypted_message(olm, crypto_store, &wanted.asker, &json, event_tx, ws_cmd_tx, ws_room_peers).await;
}

/// Answer `wanted` with `shard`, or that we have none.
#[allow(clippy::too_many_arguments)]
async fn answer_shard(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut super::file_handler::WebrtcSends,
    us: &str,
    wanted: &ShardWanted,
    shard: Option<&[u8]>,
) {
    let ShardWanted { asker, sid, cid, si } = wanted;
    let admit = shard.map(|bytes| shard_admits(us, wanted, Some(bytes.len() as u64), webrtc_peers, pending_webrtc_sends));
    if admit == Some(ShardAdmit::Later) {
        hollow_log!("[HOLLOW-VAULT] ShardRequest for {cid} si={si} from {asker} left for a later ask");
        return;
    }
    tell_shard(olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers, wanted, shard.is_some()).await;
    if let Some(bytes) = shard.filter(|_| admit == Some(ShardAdmit::Start)) {
        stream_shard(
            ws_cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends, event_tx,
            us, asker, (sid, cid), *si, bytes, super::ws_stream_transfer::RelayRank::Member,
        ).await;
        hollow_log!("[HOLLOW-VAULT] Streaming shard response si={si} ({} bytes) to {asker}", bytes.len());
    }
}

/// Serve the members waiting for shards of our own files: from the file split last, else
/// split the next one. Every ask is judged again as its bytes leave, since a member may have
/// been removed, or the channel or the post closed to them, while the split ran.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_remade(
    server_states: &HashMap<String, ServerState>,
    asks: &mut ShardAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut super::file_handler::WebrtcSends,
    local_peer: &str,
    us: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    use tokio::sync::oneshot::error::TryRecvError;
    let remade = &mut asks.remade;
    remade.waiting.retain(|(_, at)| at.elapsed() < WANTED_KEPT);
    let mut failed = None;
    if let Some((cid, done)) = &mut remade.making {
        let split = match done.try_recv() {
            Ok(split) => Some(split),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(Err("the split stopped")),
        };
        match split {
            Some(Ok(shards)) => remade.ready = Some((cid.clone(), shards, std::time::Instant::now())),
            Some(Err(why)) => {
                hollow_log!("[HOLLOW-VAULT] Our copy of {cid} gives no shards: {why}");
                failed = Some(cid.clone());
            }
            None => {}
        }
        if remade.ready.is_some() || failed.is_some() {
            remade.making = None;
        }
    }
    if remade.waiting.is_empty() && remade.ready.is_none() {
        return;
    }

    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let judged = |wanted: &ShardWanted| -> Option<(OwnCopy, crate::vault::pipeline::VaultManifest)> {
        let cs = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir).ok()?;
        let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok()?;
        let own = own_copy_for(server_states, &cs, &store, &wanted.asker, local_peer, &wanted.sid, &wanted.cid);
        if let OwnCopy::Refused(reason) = &own {
            hollow_log!("[HOLLOW-SECURITY] REJECTED {} for our file {}: {reason}", wanted.asker, wanted.cid);
        }
        Some((own, cs.load_manifest(&wanted.cid).ok().flatten()?))
    };

    let ready = remade.ready.take();
    let served = ready.as_ref().map(|(cid, _, _)| cid.clone());
    let mut last_use = ready.as_ref().map(|(_, _, at)| *at);
    for cid in served.iter().chain(&failed) {
        for wanted in remade.take_wanted(cid) {
            if !matches!(judged(&wanted), Some((OwnCopy::Here(_) | OwnCopy::Gone, _))) {
                continue;
            }
            let shard = ready.as_ref().filter(|(c, _, _)| *c == wanted.cid).and_then(|(_, shards, _)| shards.get(wanted.si as usize));
            answer_shard(
                olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends,
                us, &wanted, shard.map(Vec::as_slice),
            ).await;
            last_use = Some(std::time::Instant::now());
        }
    }

    // What waits now is other files: the one in memory makes room for the next.
    while remade.making.is_none() && let Some(wanted) = remade.next() {
        let Some((OwnCopy::Here(path), manifest)) = judged(&wanted) else { continue };
        let (tell, done) = tokio::sync::oneshot::channel();
        remade.making = Some((wanted.cid.clone(), done));
        remade.waiting.push_front((wanted, std::time::Instant::now()));
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            split_hold::wait();
            let _ = tell.send(split_again(&path, &manifest));
        });
        return;
    }
    // A phone in the background keeps no file in memory.
    let away = cfg!(any(target_os = "ios", target_os = "android")) && super::ws_client::backgrounded();
    if let (Some((cid, shards, _)), Some(at)) = (ready, last_use)
        && !away
        && at.elapsed() < REMADE_KEPT
        && remade.making.is_none()
    {
        remade.ready = Some((cid, shards, at));
    }
}

// ── The whole videos we keep, and the shards our downloads leave ─────

/// The name in files/ of the whole video behind `cid`, uploaded as `file_name`.
fn kept_video_name(cid: &str, file_name: &str) -> Option<String> {
    let path = super::file_transfer::final_file_path(cid, &crate::vault::pipeline::ext_from_filename(file_name));
    path.file_name().map(|name| name.to_string_lossy().to_string())
}

/// Keep the plaintext of an upload with no card yet, a video whose poster is posted after
/// it, whole in files/: exactly the bytes that were encrypted, so its shards can be made
/// again. Any other file already lies there under its own card.
#[allow(clippy::too_many_arguments)]
fn keep_whole_video(
    message_id: &str,
    content_id: &str,
    file_name: &str,
    ciphertext: &[u8],
    key: &[u8; 32],
    nonce: &[u8; 12],
    db_path: &str,
    db_passphrase: &str,
) -> Result<(), String> {
    let posted = crate::storage::MessageStore::lease(db_path, db_passphrase)?.get_files_for_message(message_id)?;
    let path = kept_video_name(content_id, file_name).and_then(|name| crate::storage::messages::kept_video_path(&name));
    let Some(path) = path.filter(|_| !message_id.is_empty() && posted.is_empty()) else { return Ok(()) };
    let plaintext = crate::vault::pipeline::aes_decrypt(ciphertext, key, nonce)?;
    super::at_rest::write_all(&path, &plaintext)
}

/// Note on our poster card `file_id`, just stored, that the video `cid` behind it is here.
pub(crate) fn note_kept_video(store: &crate::storage::MessageStore, file_id: &str, cid: &str, db_path: &str, db_passphrase: &str) {
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let manifest = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir)
        .ok()
        .and_then(|cs| cs.load_manifest(cid).ok().flatten());
    if let Some(name) = manifest.and_then(|m| kept_video_name(cid, &m.file_name))
        && crate::storage::messages::kept_video_path(&name).is_some_and(|p| p.is_file())
        && let Err(e) = store.note_kept_video(file_id, &name)
    {
        hollow_log!("[HOLLOW-VAULT] The video behind card {file_id} is kept but not noted: {e}");
    }
}

/// How long an uploaded video may wait for its post.
const POST_FOLLOWS_SECS: i64 = 3600;

/// Remove the videos kept for a post that never went out (the app closed, or the poster was
/// refused, between the upload and the post), and note one whose card missed it.
pub(crate) fn sweep_unposted_videos(
    cs: &crate::vault::content_store::ContentStore,
    server_states: &HashMap<String, ServerState>,
    us: &str,
    now_secs: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let Ok(noted) = store.kept_video_names() else { return };
    for sid in server_states.keys() {
        for manifest in cs.list_manifests(sid).unwrap_or_default() {
            if !super::resolver::same_identity(&manifest.creator_peer_id, us) || now_secs - manifest.created_at < POST_FOLLOWS_SECS {
                continue;
            }
            let Some(name) = kept_video_name(&manifest.content_id, &manifest.file_name).filter(|name| !noted.contains(name)) else { continue };
            let Some(path) = crate::storage::messages::kept_video_path(&name).filter(|p| p.is_file()) else { continue };
            let Ok(posters) = store.posters_of_content(&manifest.content_id) else { continue };
            match posters.iter().find(|card| super::resolver::same_identity(&card.sender_id, us)) {
                Some(card) => {
                    let _ = store.note_kept_video(&card.file_id, &name);
                }
                None => {
                    hollow_log!("[HOLLOW-VAULT] Removing the video {} whose post never went out", manifest.content_id);
                    let _ = super::at_rest::remove(&path);
                }
            }
        }
    }
}

/// `total_data_size` of a shard another member handed us to hold, whose split we were not
/// told: a shard our own download pulled has 0 there.
pub(crate) const HELD_FOR_OTHERS: u64 = 1;

/// How long the shards of a file that has not opened wait, from the last one that came, for
/// the holders of the rest.
const PULLED_KEPT_SECS: i64 = 30 * 86_400;

/// The most bytes such shards keep in one server. They count against our pledge, so past half
/// of it they would shut out the shards other members hand us.
const PULLED_KEPT_BYTES: u64 = 256 << 20;

/// The shards our downloads pulled in `sid` that only open a file for us, by content id: never
/// one a placement names us for. `None` without the members, who say which are ours to hold.
/// `only` = that file alone.
fn pulled_for_us(
    cs: &crate::vault::content_store::ContentStore,
    server_states: &HashMap<String, ServerState>,
    us: &str,
    sid: &str,
    only: Option<&str>,
) -> Option<HashMap<String, Vec<crate::vault::content_store::ShardRecord>>> {
    server_states.get(sid)?;
    let mut files: HashMap<String, Vec<_>> = HashMap::new();
    for shard in cs.pulled_shards(sid).unwrap_or_default().into_iter().filter(|s| only.is_none_or(|cid| s.content_id == cid)) {
        files.entry(shard.content_id.clone()).or_default().push(shard);
    }
    for (cid, shards) in &mut files {
        let mut placed = cs.load_placements(cid).unwrap_or_default();
        placed.extend(todays_placements(server_states, sid, cid));
        placed.retain(|p| super::resolver::same_identity(&p.target_peer, us));
        shards.retain(|shard| !placed.iter().any(|p| p.shard_index == shard.shard_index));
    }
    files.retain(|_, shards| !shards.is_empty());
    Some(files)
}

/// Whether the file behind `cid` lies rebuilt in the cache.
fn opened_here(cs: &crate::vault::content_store::ContentStore, cid: &str) -> bool {
    cs.load_manifest(cid).ok().flatten().is_some_and(|m| {
        crate::vault::pipeline::check_cache(cid, &crate::vault::pipeline::ext_from_filename(&m.file_name)).is_some()
    })
}

/// Delete the shards our downloads pulled in `sid` that have done their work or waited too
/// long: of a file that has opened, of one that gained nothing for [`PULLED_KEPT_SECS`], and
/// past the room such shards have, the files longest without a new one first (the newest
/// always stays). Never of a download still running.
pub(crate) fn release_pulled(
    cs: &crate::vault::content_store::ContentStore,
    server_states: &HashMap<String, ServerState>,
    us: &str,
    sid: &str,
    pending_vault_downloads: &HashMap<String, (String, usize, usize)>,
    now: i64,
) {
    let Some(files) = pulled_for_us(cs, server_states, us, sid, None) else { return };
    let room = match our_pledge(server_states, sid, us) {
        0 => PULLED_KEPT_BYTES,
        pledge => PULLED_KEPT_BYTES.min(pledge / 2),
    };
    let mut files: Vec<_> = files
        .into_iter()
        .filter(|(cid, _)| !pending_vault_downloads.contains_key(cid))
        .map(|(cid, shards)| (shards.iter().map(|s| s.stored_at).max().unwrap_or(0), cid, shards))
        .collect();
    files.sort_by_key(|(newest, ..)| std::cmp::Reverse(*newest));
    let mut kept = 0u64;
    for (newest, cid, shards) in files {
        let bytes = shards.iter().fold(0u64, |sum, s| sum.saturating_add(s.shard_size));
        let fits = kept == 0 || kept.saturating_add(bytes) <= room;
        if fits && now - newest < PULLED_KEPT_SECS && !opened_here(cs, &cid) {
            kept = kept.saturating_add(bytes);
        } else {
            drop_pulled(cs, sid, &cid, &shards);
        }
    }
}

fn drop_pulled(cs: &crate::vault::content_store::ContentStore, sid: &str, cid: &str, shards: &[crate::vault::content_store::ShardRecord]) {
    let dropped = shards.iter().filter(|s| cs.delete_shard(sid, &s.shard_key).is_ok()).count();
    hollow_log!("[HOLLOW-VAULT] Dropped {dropped} shards of {cid} pulled only to open it");
}

/// The shards of each download that just opened its file, dropped.
pub(crate) fn release_opened(
    asks: &mut ShardAsks,
    pending_vault_downloads: &HashMap<String, (String, usize, usize)>,
    server_states: &HashMap<String, ServerState>,
    us: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let ended: Vec<(String, String)> = asks
        .pulls
        .iter_mut()
        .filter(|(cid, book)| !book.running.is_empty() && !pending_vault_downloads.contains_key(*cid))
        .map(|(cid, book)| (cid.clone(), std::mem::take(&mut book.running)))
        .collect();
    if ended.is_empty() {
        return;
    }
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return };
    for (cid, sid) in ended {
        if opened_here(&cs, &cid)
            && let Some(shards) = pulled_for_us(&cs, server_states, us, &sid, Some(&cid)).and_then(|mut files| files.remove(&cid))
        {
            drop_pulled(&cs, &sid, &cid, &shards);
        }
    }
}

/// A peer's order to delete vault content: only a member holding Manage Server in the
/// server named, and it reaches only that server's shards and placements.
pub(crate) async fn handle_shard_delete(
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: &str,
    sid: String,
    cid: String,
    db_path: &str,
    db_passphrase: &str,
) {
    let allowed = server_states.get(&sid).is_some_and(|s| {
        s.is_member(sender_peer_id)
            && s.has_permission(sender_peer_id, crate::crdt::operations::Permission::MANAGE_SERVER)
    });
    if !allowed {
        hollow_log!("[HOLLOW-SECURITY] REJECTED ShardDelete for {cid} from {sender_peer_id}: no Manage Server in {sid}");
        return;
    }
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    if let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
        let _ = cs.delete_content(&sid, &cid);
        let _ = cs.delete_placements(&sid, &cid);
    }
    hollow_log!("[HOLLOW-VAULT] Shard content deleted: cid={cid}");
    let _ = event_tx.send(NetworkEvent::ShardDeleted {
        server_id: sid, content_id: cid,
    }).await;
}

/// `Err` when a reconstructed vault file is not the one its cards commit to. A linked
/// card that refuses it is unlinked and this try completes nothing; the next one stands.
fn vault_bytes_checked(content_id: &str, plaintext: &[u8], db_path: &str, db_passphrase: &str) -> Result<(), String> {
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase)?;
    match super::file_commit::vault_plaintext_judged(&store, content_id, plaintext, None, true) {
        Err(reason) => {
            hollow_log!("[HOLLOW-SECURITY] REFUSED vault content {content_id}: {reason}");
            Err(super::file_handler::FORGED_FILE_ERROR.to_string())
        }
        Ok(0) => Ok(()),
        Ok(_) => Err(VAULT_RECHECK.to_string()),
    }
}

/// The error of a vault download that unlinked a card naming content it does not commit
/// to: whoever asked may have asked for that card, so the next try decides.
pub(crate) const VAULT_RECHECK: &str = "Couldn't confirm this file. Try again.";

/// A vault manifest from a peer. It carries the file's key and names the message
/// whose card it backs, so it lands only from the member who created it, and relinks
/// only that creator's own file card. Where another creator's manifest (or another card)
/// already names the content, it never replaces that one: it is kept as a candidate of
/// the creator's own card, which a rebuild that card accepts proves (HOL-SEC-024).
pub(crate) fn ingest_vault_manifest(
    server_states: &HashMap<String, ServerState>,
    local_peer: &str,
    sender_peer_id: &str,
    sid: &str,
    chid: &str,
    manifest: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(manifest) = serde_json::from_str::<crate::vault::pipeline::VaultManifest>(manifest) else {
        return;
    };
    let creator = super::resolver::resolve(&manifest.creator_peer_id);
    let refusal = if !server_states.get(sid).is_some_and(|s| s.is_member(sender_peer_id)) {
        Some("not a member of the server")
    } else if super::resolver::resolve(sender_peer_id) != creator {
        Some("the manifest names another creator")
    } else if manifest.channel_id != chid || !crate::vault::content_store::is_content_id(&manifest.content_id) {
        Some("malformed manifest")
    } else {
        manifest.shape_refused()
    };
    if let Some(reason) = refusal {
        hollow_log!("[HOLLOW-SECURITY] REJECTED vault manifest {} from {sender_peer_id}: {reason}", manifest.content_id);
        return;
    }
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else {
        return;
    };
    let Ok(ms) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let cid = manifest.content_id.clone();
    // The creator's own cards of the post its manifest names.
    let post: Vec<crate::storage::StoredFile> = if manifest.message_id.is_empty() {
        Vec::new()
    } else {
        ms.get_files_for_message(&manifest.message_id).unwrap_or_default()
    };
    let own_post = |card: &crate::storage::StoredFile| card.message_id.as_deref() == Some(manifest.message_id.as_str())
        && super::resolver::resolve(&card.sender_id) == creator;
    let held = cs.load_manifest(&cid).ok().flatten();
    let in_force = match (&held, cs.manifest_home(&cid).ok().flatten()) {
        // The creator's own manifest of this post again.
        (Some(held), Some((home, _, _))) => {
            home == sid && super::resolver::resolve(&held.creator_peer_id) == creator && held.message_id == manifest.message_id
        }
        // Another card already named the content (its manifest since gone): not first.
        _ => ms.files_with_content_id(&cid).unwrap_or_default().iter().all(own_post),
    };
    if !in_force {
        let Some(state) = server_states.get(sid) else { return };
        let local = super::resolver::resolve(local_peer);
        let now = now_ms() / 1000;
        let mut kept = 0;
        for card in post.iter().filter(|c| own_post(c)) {
            let linked = ms.get_content_id_for_file(&card.file_id).ok().flatten().filter(|c| !c.is_empty());
            let why = channel_refuses_handover(state, &local, chid)
                .or_else(|| handed_manifest_refused(sid, chid, card, linked.as_deref(), &manifest));
            // The write lock first: it reads before it writes, which fails at once when another
            // connection wrote in between, and nobody sends this manifest again.
            if why.is_none()
                && cs.batch(|cs| cs.hear_manifest(&card.file_id, &creator, &creator, sid, chid, &as_the_card_says(manifest.clone(), card), now)).unwrap_or(false)
            {
                kept += 1;
            }
        }
        hollow_log!(
            "[HOLLOW-SECURITY] Vault manifest {cid} from {sender_peer_id}: another creator's names that content, kept only as a candidate of {kept} card(s) of its own"
        );
        return;
    }
    let _ = cs.save_manifest(sid, chid, &manifest);
    if manifest.message_id.is_empty() {
        return;
    }
    if post.iter().all(own_post) {
        let _ = ms.set_file_content_id(&manifest.message_id, &cid);
        // Only the creator's own cards stop asking: their manifest came.
        for card in &post {
            let _ = cs.forget_heard_card(&card.file_id);
        }
    } else {
        hollow_log!("[HOLLOW-SECURITY] REJECTED vault relink of {} from {sender_peer_id}: not its file card", manifest.message_id);
    }
}

// ── Manifests a card is handed: candidates until its rebuild proves one ──

/// Largest manifest a channel answer hands over or takes: an honest one is a few KiB
/// (at most 30 shard hashes).
pub(crate) const HANDED_MANIFEST_MAX: usize = 16 * 1024;

/// The error of a rebuild from a handed manifest that proves nothing about it.
pub(crate) const HEARD_UNPROVEN: &str = "This file's vault record is damaged, so it can't be downloaded.";

/// A press asks for a card's manifest at most this often (a double tap asks one member).
const CARD_ASK_GAP: std::time::Duration = std::time::Duration::from_secs(10);

/// A card's asked members are forgotten this long after its last ask.
const CARD_ASK_FORGET: std::time::Duration = std::time::Duration::from_secs(3600);

/// Members one card's asks remember before they go round again.
const MAX_CARD_ASKED: usize = 16;

/// Members a server needs before its files go to the vault (Dart `isVaultMode`); the
/// harness's vault servers are trios.
pub(crate) const VAULT_MIN_MEMBERS: usize = if cfg!(test) { 3 } else { 6 };

/// How long a download goes by a card's candidate manifest without an answer.
const HEARD_PULL_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// A download by a card's candidate that ends with no shard of `cid` here or on its way
/// (`have`) and every holder it asked silent or without one: the candidate names content
/// nobody holds and would strand its card, so it goes and the card asks again. True when
/// dropped.
fn drop_unheld_candidate(asks: &ShardAsks, cid: &str, have: usize, db_path: &str, db_passphrase: &str) -> bool {
    let Some(pull) = heard_pull(cid) else { return false };
    if have > 0 || asks.pulls.get(cid).is_none_or(|book| book.passed.is_empty()) {
        return false;
    }
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return false };
    hollow_log!("[HOLLOW-SECURITY] No member holds the content {cid} handed to card {} by {}: dropped", pull.fid, pull.source);
    pull.disproven(&cs, cid);
    true
}

/// A download that goes by card `fid`'s candidate manifest from `source`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeardPull {
    pub fid: String,
    pub source: String,
}

impl HeardPull {
    /// The rebuild or the holders proved this candidate wrong: drop it, and the download
    /// of `cid` stops going by it.
    fn disproven(&self, cs: &crate::vault::content_store::ContentStore, cid: &str) {
        let _ = cs.forget_candidate(&self.fid, &self.source);
        end_heard_pull(cid);
    }
}

type HeardPulls = HashMap<String, (HeardPull, std::time::Instant)>;

/// The downloads that go by a card's candidate, by content id. Process-wide, as a shard's
/// arrival rebuilds outside the event loop's books; one card per content at a time (the
/// latest press), at most [`MAX_SHARD_ASKS`].
fn heard_pulls() -> std::sync::MutexGuard<'static, HeardPulls> {
    static BOOK: std::sync::LazyLock<std::sync::Mutex<HeardPulls>> = std::sync::LazyLock::new(Default::default);
    BOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// From now on the download of `cid` goes by card `fid`'s candidate from `source`.
pub(crate) fn note_heard_pull(cid: &str, fid: &str, source: &str) {
    let mut book = heard_pulls();
    book.retain(|_, (_, at)| at.elapsed() < HEARD_PULL_TTL);
    book.insert(cid.to_string(), (HeardPull { fid: fid.to_string(), source: source.to_string() }, std::time::Instant::now()));
    while book.len() > MAX_SHARD_ASKS {
        let Some(oldest) = book.iter().min_by_key(|(_, (_, at))| *at).map(|(key, _)| key.clone()) else { break };
        book.remove(&oldest);
    }
}

/// The card candidate the download of `cid` goes by, if any.
pub(crate) fn heard_pull(cid: &str) -> Option<HeardPull> {
    heard_pulls().get(cid).filter(|(_, at)| at.elapsed() < HEARD_PULL_TTL).map(|(pull, _)| pull.clone())
}

fn end_heard_pull(cid: &str) {
    heard_pulls().remove(cid);
}

/// The vault content `card` stands for: a video poster's own, else the one its row was
/// linked to.
fn card_content_id(store: &crate::storage::MessageStore, card: &crate::storage::StoredFile) -> Option<String> {
    match &card.video_thumb {
        Some(v) => Some(v.cid.clone()),
        None => store.get_content_id_for_file(&card.file_id).ok().flatten().filter(|cid| !cid.is_empty()),
    }
}

/// The manifest a channel answer in `sid`/`chid` hands over with `card`: only one its
/// creator sent us, for exactly that post and channel; never one handed to us.
fn manifest_to_hand(
    store: &crate::storage::MessageStore,
    cs: &crate::vault::content_store::ContentStore,
    sid: &str,
    chid: &str,
    card: &crate::storage::StoredFile,
) -> Option<String> {
    if card.context_type != "channel" || card.context_id != format!("{sid}:{chid}") {
        return None;
    }
    let mid = card.message_id.as_deref()?;
    let cid = card_content_id(store, card)?;
    let (home, channel, creator) = cs.manifest_home(&cid).ok()??;
    let author = super::resolver::resolve(&card.sender_id);
    if home != sid || channel != chid || super::resolver::resolve(&creator) != author {
        return None;
    }
    let manifest = cs.load_manifest(&cid).ok()??;
    if manifest.message_id != mid || manifest.channel_id != chid {
        return None;
    }
    serde_json::to_string(&manifest).ok().filter(|json| json.len() <= HANDED_MANIFEST_MAX)
}

/// Whether a channel sync answer of `chid` may carry vault manifests: never for a
/// restricted channel, whose files are never vaulted, whatever a stale row says (the
/// manifest is the file's key).
pub(crate) fn hands_manifests_in(state: Option<&ServerState>, chid: &str) -> bool {
    state.is_some_and(|s| s.channels.contains_key(chid) && !s.channel_uses_subgroup(chid))
}

/// Give each card of a channel answer the manifest we may hand over with it (A1/A2: a
/// member away at the post gets the card by sync, and the manifest only with it), while
/// they fit `room` more bytes of the page; the rest stay for a card's own ask. The
/// caller judged that the asker may read the channel and that it has no subgroup. The
/// manifest is the file's key, so a deleted post's goes only to an asker that `is_ours`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_handed_manifests(
    store: &crate::storage::MessageStore,
    db_path: &str,
    db_passphrase: &str,
    sid: &str,
    chid: &str,
    items: &mut [SyncMessageItem],
    mut room: usize,
    is_ours: bool,
) {
    if !items.iter().any(|i| i.file_meta.is_some()) {
        return;
    }
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return };
    for fm in items.iter_mut().filter_map(|i| i.file_meta.as_mut()) {
        let Ok(Some(card)) = store.get_file_metadata(&fm.fid) else { continue };
        if !is_ours && super::file_handler::message_deleted(store, &card) {
            continue;
        }
        let Some(json) = manifest_to_hand(store, &cs, sid, chid, &card) else { continue };
        // `,"vm":` and the string's quotes and escapes.
        let cost = super::sync_handler::json_len(&json) + 6;
        if cost > room {
            continue;
        }
        room -= cost;
        fm.vm = Some(Box::new(json));
    }
}

/// Why no manifest handed over in `chid` may be kept by `local`, `None` when one may:
/// we read the channel, and it has no subgroup (its files are never vaulted).
pub(crate) fn channel_refuses_handover(state: &ServerState, local: &str, chid: &str) -> Option<&'static str> {
    if !state.is_member(local) || !state.channels.contains_key(chid) || !state.can_see_channel(local, chid) {
        return Some("not a channel we read");
    }
    state.channel_uses_subgroup(chid).then_some("a restricted channel's files are never vaulted")
}

/// Why a manifest handed over with `card` (a channel card we hold) may not be kept as
/// its candidate, `None` when it may. Nobody signs a manifest, so it must fit what the
/// card's author signed: their post, their channel, a committed id, and for a video
/// poster the very content its id commits to. `card_cid` is the content the card is
/// already linked to. The content it names may be another card's claim too: only the
/// rebuild decides, card by card.
pub(crate) fn handed_manifest_refused(
    sid: &str,
    chid: &str,
    card: &crate::storage::StoredFile,
    card_cid: Option<&str>,
    manifest: &crate::vault::pipeline::VaultManifest,
) -> Option<&'static str> {
    if card.context_type != "channel" || card.context_id != format!("{sid}:{chid}") {
        return Some("the card is not of this channel");
    }
    if !super::file_commit::is_committed_id(&card.file_id) {
        return Some("the card's id commits to nothing");
    }
    if card.message_id.as_deref() != Some(manifest.message_id.as_str()) || manifest.channel_id != chid {
        return Some("the manifest names another post");
    }
    if super::resolver::resolve(&manifest.creator_peer_id) != super::resolver::resolve(&card.sender_id) {
        return Some("the manifest names another creator than the card's author");
    }
    if !crate::vault::content_store::is_content_id(&manifest.content_id) {
        return Some("malformed manifest");
    }
    if let Some(why) = manifest.shape_refused() {
        return Some(why);
    }
    match &card.video_thumb {
        Some(video) if video.cid != manifest.content_id => Some("the card's video is other content"),
        Some(_) => None,
        None if card_cid.is_some() => Some("the card already names its content"),
        None => None,
    }
}

/// `manifest` with what the card's id commits to in place of the sender's word: the
/// name (and so the cache file's extension) and type, the card's time, the default tier.
fn as_the_card_says(
    mut manifest: crate::vault::pipeline::VaultManifest,
    card: &crate::storage::StoredFile,
) -> crate::vault::pipeline::VaultManifest {
    match &card.video_thumb {
        Some(video) => {
            manifest.file_name = video.name.clone();
            let ext: String = video.ext.chars().filter(char::is_ascii_alphanumeric).collect();
            manifest.mime_type = if ext.is_empty() { "application/octet-stream".into() } else { format!("video/{ext}") };
        }
        None => {
            manifest.file_name = card.file_name.clone();
            manifest.mime_type = card.mime_type.clone();
        }
    }
    manifest.created_at = if card.created_at > 100_000_000_000 { card.created_at / 1000 } else { card.created_at };
    manifest.storage_tier = "standard".into();
    manifest
}

/// Keep, as candidates of their cards, the manifests a landed channel page handed over:
/// `handed` = (card file id, the row's post, manifest JSON) of the rows ingest accepted,
/// given by identity `source` (the page's sender). Judged against the cards we STORED,
/// never the page; nothing is written to a card until a rebuild its card accepts proves
/// one (`promote_heard`). The caller judged the channel (`channel_refuses_handover`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn hear_handed_manifests(
    store: &crate::storage::MessageStore,
    sid: &str,
    chid: &str,
    source: &str,
    handed: &[(String, String, String)],
    db_path: &str,
    db_passphrase: &str,
) {
    if handed.is_empty() {
        return;
    }
    let source = super::resolver::resolve(source);
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return };
    let now = now_ms() / 1000;
    cs.batch(|cs| {
        for (fid, mid, json) in handed {
            let Ok(Some(card)) = store.get_file_metadata(fid) else { continue };
            if card.message_id.as_deref() != Some(mid.as_str()) {
                continue;
            }
            let Ok(manifest) = serde_json::from_str::<crate::vault::pipeline::VaultManifest>(json) else {
                hollow_log!("[HOLLOW-SECURITY] REJECTED a handed vault manifest for {fid}: it does not parse");
                continue;
            };
            let card_cid = store.get_content_id_for_file(fid).ok().flatten().filter(|cid| !cid.is_empty());
            if let Some(why) = handed_manifest_refused(sid, chid, &card, card_cid.as_deref(), &manifest) {
                hollow_log!("[HOLLOW-SECURITY] REJECTED a handed vault manifest for {fid}: {why}");
                continue;
            }
            let author = super::resolver::resolve(&card.sender_id);
            let manifest = as_the_card_says(manifest, &card);
            if cs.hear_manifest(fid, &source, &author, sid, chid, &manifest, now).unwrap_or(false) {
                hollow_log!("[HOLLOW-VAULT] Heard the manifest of {} with its card {fid} from {source}", manifest.content_id);
            }
        }
    });
}

/// [`hear_handed_manifests`] off the event loop, after the page committed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn hear_handed_manifests_off_loop(
    state: Option<&ServerState>,
    sid: &str,
    chid: &str,
    local_peer: &str,
    source: &str,
    handed: Vec<(String, String, String)>,
    db_path: &str,
    db_passphrase: &str,
) {
    let Some(state) = state.filter(|_| !handed.is_empty()) else { return };
    if let Some(why) = channel_refuses_handover(state, &super::resolver::resolve(local_peer), chid) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED {} handed vault manifest(s) in {chid}: {why}", handed.len());
        return;
    }
    let (sid, chid, source, path, pass) = (sid.to_string(), chid.to_string(), source.to_string(), db_path.to_string(), db_passphrase.to_string());
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) {
            hear_handed_manifests(&store, &sid, &chid, &source, &handed, &path, &pass);
        }
    })
    .await;
}

/// The manifest a download of `cid` goes by, and the card candidate it is when the
/// download goes by one (a press on that card, `note_heard_pull`). A candidate pins no
/// erasure shard hashes: they are its sender's word, and a held shard is deleted for not
/// matching a pin. Replication pins only the content id, which the rebuild checks anyway.
pub(crate) fn download_manifest(
    cs: &crate::vault::content_store::ContentStore,
    cid: &str,
) -> Result<Option<(crate::vault::pipeline::VaultManifest, Option<HeardPull>)>, String> {
    if let Some(pull) = heard_pull(cid)
        && let Some(candidate) = cs.candidate_of(&pull.fid, &pull.source, cid)?
    {
        let mut manifest = candidate.manifest;
        manifest.shard_hashes.clear();
        return Ok(Some((manifest, Some(pull))));
    }
    Ok(cs.load_manifest(cid)?.map(|manifest| (manifest, None)))
}

/// What a cached rebuild of a download's content does for it.
enum CacheHit {
    /// It is the file the download's card commits to.
    Stands,
    /// Rebuild instead (nothing proves a candidate's card by the cache alone).
    Rebuild,
    Refused(String),
}

/// Judge the cached plaintext of `cid` at `path` for this download: a candidate's card
/// (linked when it accepts) or every card linked to the content (one that refuses is
/// unlinked, and this try completes nothing).
fn cache_judged(
    cs: &crate::vault::content_store::ContentStore,
    cid: &str,
    path: &std::path::Path,
    heard: Option<&HeardPull>,
    db_path: &str,
    db_passphrase: &str,
) -> CacheHit {
    // The cache proves the content only beside a manifest of ours that rebuilt it.
    if heard.is_some() && !cs.load_manifest(cid).ok().flatten().is_some() {
        return CacheHit::Rebuild;
    }
    let (Ok(plaintext), Ok(store)) = (super::at_rest::read_all(path), crate::storage::MessageStore::lease(db_path, db_passphrase)) else {
        return CacheHit::Rebuild;
    };
    let card = heard.and_then(|pull| store.get_file_metadata(&pull.fid).ok().flatten());
    if let (Some(pull), None) = (heard, &card) {
        pull.disproven(cs, cid);
        return CacheHit::Refused(HEARD_UNPROVEN.to_string());
    }
    match super::file_commit::vault_plaintext_judged(&store, cid, &plaintext, card.as_ref(), true) {
        Err(why) => {
            hollow_log!("[HOLLOW-SECURITY] REFUSED the cached vault content {cid} for this download: {why}");
            match heard {
                Some(pull) => {
                    pull.disproven(cs, cid);
                    CacheHit::Refused(HEARD_UNPROVEN.to_string())
                }
                None => CacheHit::Refused(super::file_handler::FORGED_FILE_ERROR.to_string()),
            }
        }
        Ok(unlinked) => {
            if let Some(pull) = heard {
                let _ = store.link_file_content(&pull.fid, cid);
                let _ = cs.forget_heard_card(&pull.fid);
                end_heard_pull(cid);
            }
            if unlinked > 0 { CacheHit::Refused(VAULT_RECHECK.to_string()) } else { CacheHit::Stands }
        }
    }
}

/// Why a vault rebuild failed.
pub(crate) enum RebuildFailed {
    /// The shards did not rebuild the content (one of them is bad, or a handed manifest's
    /// geometry is wrong; nothing tells which): pull them again.
    Shards(String),
    /// The content is right but is not the file its cards (or a handed manifest) name.
    File(String),
}

/// Rebuild `content_id` from `packed` by `manifest` and check the file against its
/// cards. A card's candidate (`heard`) is judged only once the shards rebuilt the content
/// itself: then a wrong key, size or file is the candidate's fault and it is dropped, and
/// a file its card accepts makes it ours (`promote_heard`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebuild_checked(
    cs: &crate::vault::content_store::ContentStore,
    content_id: &str,
    manifest: &crate::vault::pipeline::VaultManifest,
    heard: Option<&HeardPull>,
    packed: &[Option<Vec<u8>>],
    db_path: &str,
    db_passphrase: &str,
) -> Result<Vec<u8>, RebuildFailed> {
    let Some(pull) = heard else {
        let ciphertext = crate::vault::pipeline::rebuild_ciphertext(manifest, packed).map_err(RebuildFailed::Shards)?;
        // The content rebuilt, so its copies are sound: a key that does not open it is
        // the manifest's fault, never theirs.
        let plaintext = crate::vault::pipeline::decrypt_content(manifest, &ciphertext).map_err(RebuildFailed::File)?;
        vault_bytes_checked(content_id, &plaintext, db_path, db_passphrase).map_err(RebuildFailed::File)?;
        settle_proven(cs, manifest, &ciphertext);
        return Ok(plaintext);
    };
    let ciphertext = crate::vault::pipeline::rebuild_ciphertext(manifest, packed).map_err(RebuildFailed::Shards)?;
    let proven = crate::vault::pipeline::decrypt_content(manifest, &ciphertext)
        .map_err(|_| "its key does not open the content")
        .and_then(|plaintext| {
            let store = crate::storage::MessageStore::lease(db_path, db_passphrase).map_err(|_| "the store is closed")?;
            promote_heard(cs, &store, pull, content_id, &plaintext, packed).map(|unlinked| (plaintext, unlinked))
        });
    if proven.is_ok()
        && let Ok(Some(held)) = cs.load_manifest(content_id)
    {
        settle_proven(cs, &held, &ciphertext);
    }
    match proven {
        Ok((plaintext, 0)) => Ok(plaintext),
        Ok(_) => Err(RebuildFailed::File(VAULT_RECHECK.to_string())),
        Err(why) => {
            hollow_log!("[HOLLOW-SECURITY] REFUSED the manifest of {content_id} handed to card {} by {}: {why}", pull.fid, pull.source);
            pull.disproven(cs, content_id);
            Err(RebuildFailed::File(HEARD_UNPROVEN.to_string()))
        }
    }
}

/// After card `pull.fid`'s candidate rebuilt `cid` into `plaintext`, keep it as ours
/// and link the card, only when THAT card accepts the bytes (its id commits to them; a
/// poster's to the content itself) and the file is the size it names. Another card
/// linked to the content that refuses them is unlinked, never a veto (their count comes
/// back). The proven manifest stands for the content from then on, in place of one
/// another creator sent first or one with another key. Its erasure shard hashes are kept
/// only when an encode of the rebuilt content gives the same ones.
pub(crate) fn promote_heard(
    cs: &crate::vault::content_store::ContentStore,
    store: &crate::storage::MessageStore,
    pull: &HeardPull,
    cid: &str,
    plaintext: &[u8],
    packed: &[Option<Vec<u8>>],
) -> Result<usize, &'static str> {
    let Ok(Some(candidate)) = cs.candidate_of(&pull.fid, &pull.source, cid) else { return Err("no handed manifest") };
    let mut manifest = candidate.manifest;
    let Ok(Some(card)) = store.get_file_metadata(&pull.fid) else { return Err("its card is gone") };
    if manifest.original_size != plaintext.len() as u64 {
        return Err("the file is not the size its manifest names");
    }
    if let Some(why) = match &card.video_thumb {
        Some(video) => (video.cid != cid).then_some("the card's video is other content"),
        None => super::file_commit::content_refused(&card, plaintext.len() as u64, &super::file_commit::sha256_hex(plaintext)),
    } {
        return Err(why);
    }
    if manifest.k > 0 {
        let k = manifest.k as usize;
        let m = manifest.m as usize;
        let hashes: Option<Vec<String>> = crate::vault::erasure::decode(packed, k, m)
            .and_then(|ct| crate::vault::erasure::encode(&ct, k, m, cid))
            .ok()
            .map(|shards| shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect());
        if hashes.as_ref() != Some(&manifest.shard_hashes) {
            manifest.shard_hashes.clear();
        }
    }
    let unlinked = super::file_commit::vault_plaintext_judged(store, cid, plaintext, Some(&card), true)?;
    let author = super::resolver::resolve(&card.sender_id);
    let kept = match cs.load_manifest(cid) {
        Ok(None) => cs.fill_manifest(&candidate.server_id, &candidate.channel_id, &manifest).map(|_| ()),
        Ok(Some(held))
            if super::resolver::resolve(&held.creator_peer_id) == author
                && held.encryption_key == manifest.encryption_key
                && held.nonce == manifest.nonce
                && (held.k, held.m, held.original_size) == (manifest.k, manifest.m, manifest.original_size) =>
        {
            Ok(())
        }
        Ok(Some(_)) => cs.save_manifest(&candidate.server_id, &candidate.channel_id, &manifest),
        Err(e) => Err(e),
    };
    kept.map_err(|_| "the store refused it")?;
    store.link_file_content(&pull.fid, cid).map_err(|_| "the card could not be linked")?;
    let _ = cs.forget_heard_card(&pull.fid);
    end_heard_pull(cid);
    hollow_log!("[HOLLOW-VAULT] The manifest handed to card {} rebuilt {cid}: kept as ours", pull.fid);
    Ok(unlinked)
}

/// Drop the handed manifests the retention sweep would have taken with the creator's:
/// of a server we no longer hold, of a card gone or expired, or of a card older than its
/// server's retention. A deleted post's loses the manifest and goes on naming its content.
pub(crate) fn sweep_heard_manifests(
    cs: &crate::vault::content_store::ContentStore,
    server_states: &HashMap<String, ServerState>,
    now_secs: i64,
) -> usize {
    let cutoff = |sid: &str| {
        let state = server_states.get(sid)?;
        let policy = crate::vault::adaptive::retention_for_tier(crate::vault::content_store::StorageTier::Standard, &state.settings);
        crate::vault::adaptive::parse_retention_days(&policy).map(|days| now_secs - days as i64 * 86400)
    };
    let mut dropped = 0;
    for (fid, sid, posted, held) in cs.heard_cards().unwrap_or_default() {
        let gone = !server_states.contains_key(&sid)
            || posted.map_or(!held, |at| cutoff(&sid).is_some_and(|cut| at < cut));
        // Counted once: a card already stripped goes in silence.
        if (posted.is_none() || gone) && cs.strip_heard_card(&fid).unwrap_or(false) {
            dropped += 1;
        }
        if gone {
            let _ = cs.forget_heard_card(&fid);
        }
    }
    if dropped > 0 {
        hollow_log!("[HOLLOW-VAULT] Retention: dropped the handed manifests of {dropped} card(s)");
    }
    dropped
}

/// Whether `state` puts its members' files in the vault (Dart `isVaultMode`).
pub(crate) fn server_uses_vault(state: &ServerState) -> bool {
    state.members_list().len() >= VAULT_MIN_MEMBERS
}

/// A card's missing manifest is asked for only when the card is a file of an open
/// channel we read in a server that vaults, never a voice note (never vaulted), whose
/// manifest we hold neither from its creator nor as a candidate.
fn card_lacks_manifest(
    store: &crate::storage::MessageStore,
    cs: &crate::vault::content_store::ContentStore,
    state: &ServerState,
    local: &str,
    card: &crate::storage::StoredFile,
) -> Option<(String, String, String)> {
    if card.context_type != "channel" || !super::file_commit::is_committed_id(&card.file_id) {
        return None;
    }
    if super::file_handler::is_voice_note_exempt(card.size_bytes, &card.file_name, &card.file_ext, true) {
        return None;
    }
    let (sid, chid) = card.context_id.split_once(':')?;
    if !server_uses_vault(state) || channel_refuses_handover(state, local, chid).is_some() {
        return None;
    }
    let mid = card.message_id.clone()?;
    if card_content_id(store, card).is_some_and(|cid| cs.load_manifest(&cid).ok().flatten().is_some()) {
        return None;
    }
    if cs.heard_content_of_card(&card.file_id).ok().flatten().is_some() {
        return None;
    }
    Some((sid.to_string(), chid.to_string(), mid))
}

/// The members a press asks for `card`'s manifest in turn: its author first, then the
/// others by standing.
fn card_ask_order(state: &ServerState, author: &str, masters: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut masters: Vec<String> = masters.into_iter().collect();
    masters.sort();
    masters.dedup();
    let others = masters.iter().filter(|m| *m != author).cloned();
    let mut order: Vec<String> = masters.iter().filter(|m| *m == author).cloned().collect();
    order.extend(super::standing::rank_masters(state, others));
    order
}

/// A person pressed `card`, which we hold without its vault manifest (a 0.15.1 or 0.15.2
/// post, or one whose manifest never reached us): ask the next member for its post by
/// message id through the channel's ordinary sync ask, whose answer hands the manifest
/// over with the card, judged like any (`hear_handed_manifests`). Each press asks the next
/// member who may serve the channel and was not asked yet (`next_card_asker`). True when
/// an ask went.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_card_manifests(
    asks: &mut ShardAsks,
    channel_asks: &mut super::channel_asks::ChannelAsks,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer: &str,
    card: &crate::storage::StoredFile,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    use super::channel_asks::{Shape, Slot};
    let local = super::resolver::resolve(local_peer);
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return false };
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return false };
    let Some(state) = card.context_id.split_once(':').and_then(|(sid, _)| server_states.get(sid)) else { return false };
    let Some((sid, chid, mid)) = card_lacks_manifest(&store, &cs, state, &local, card) else { return false };
    let mut holders: Vec<_> = super::channel_asks::holders(ws_room_peers, state, &local, &chid)
        .into_iter()
        .filter(|h| !channel_asks.is_legacy(&h.device))
        .collect();
    holders.sort_by(|a, b| a.device.cmp(&b.device));
    let author = super::resolver::resolve(&card.sender_id);
    let order = card_ask_order(state, &author, holders.iter().map(|h| h.master.clone()));
    let Some(master) = next_card_asker(asks, &card.file_id, &order) else { return false };
    let now = std::time::Instant::now();
    let Some(device) = holders.iter().find(|h| h.master == master).map(|h| h.device.clone()) else { return false };
    let Some(nonce) = channel_asks.record(&sid, &chid, &device, Slot::Aside, Shape::Ids { ids: vec![mid.clone()] }, None, now) else {
        return false;
    };
    hollow_log!("[HOLLOW-VAULT] Asking {device} for the post of card {} to get its vault manifest", card.file_id);
    super::sync_handler::send_via(
        ws_cmd_tx, &mut super::sync_handler::Via::Carry, &device,
        &super::history_peek::pinned_request(&sid, &chid, std::slice::from_ref(&mid), nonce),
    );
    true
}

/// How long a press waits for an ask's answer to hand its card a manifest; past it the
/// press is told the vault has nothing to pull by.
pub(crate) const PRESS_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// At most this many presses wait at once.
const MAX_PRESSES: usize = 32;

fn answer_press(reply: Option<tokio::sync::oneshot::Sender<super::VaultCardPress>>, press: super::VaultCardPress) {
    if let Some(reply) = reply {
        let _ = reply.send(press);
    }
}

/// Park a press on card `fid` until an ask's answer hands the card a manifest. A second
/// press on the card takes the place of the first.
fn park_press(asks: &mut ShardAsks, fid: &str, reply: Option<tokio::sync::oneshot::Sender<super::VaultCardPress>>) {
    let Some(reply) = reply else { return };
    if !asks.presses.contains_key(fid) && asks.presses.len() >= MAX_PRESSES {
        answer_press(Some(reply), super::VaultCardPress::NotVaulted);
        return;
    }
    if let Some((older, _)) = asks.presses.insert(fid.to_string(), (reply, std::time::Instant::now())) {
        answer_press(Some(older), super::VaultCardPress::NotVaulted);
    }
}

/// The parked presses whose card now has a manifest to pull by (handed by an ask's
/// answer, or linked meanwhile), to press again; a press past [`PRESS_WAIT`] is told the
/// vault has nothing to pull by.
pub(crate) fn due_presses(
    asks: &mut ShardAsks,
    db_path: &str,
    db_passphrase: &str,
) -> Vec<(String, tokio::sync::oneshot::Sender<super::VaultCardPress>)> {
    if asks.presses.is_empty() {
        return Vec::new();
    }
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let cs = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir).ok();
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();
    // As `handle_card_pressed` reads the card, so a press found ready never parks again.
    let ready = |fid: &str| {
        let (Some(cs), Some(store)) = (&cs, &store) else { return false };
        let Ok(Some(card)) = store.get_file_metadata(fid) else { return false };
        (card.video_thumb.is_none() && card_content_id(store, &card).is_some())
            || cs.card_candidate(fid, &super::resolver::resolve(&card.sender_id)).ok().flatten().is_some()
    };
    let (mut due, mut expired) = (Vec::new(), Vec::new());
    for (fid, (_, at)) in &asks.presses {
        if ready(fid) {
            due.push(fid.clone());
        } else if at.elapsed() >= PRESS_WAIT {
            expired.push(fid.clone());
        }
    }
    for fid in expired {
        if let Some((reply, _)) = asks.presses.remove(&fid) {
            hollow_log!("[HOLLOW-VAULT] No member handed card {fid} a manifest in time");
            answer_press(Some(reply), super::VaultCardPress::NotVaulted);
        }
    }
    due.into_iter().filter_map(|fid| asks.presses.remove(&fid).map(|(reply, _)| (fid, reply))).collect()
}

/// A person pressed card `file_id` (a channel file): a linked card is Dart's own vault
/// download, a card with a candidate manifest downloads by it here (the rebuild proves or
/// drops it), and a card with none asks the next member for it, its press waiting for
/// the answer (`due_presses`). `reply` hears which.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_card_pressed(
    server_states: &mut HashMap<String, ServerState>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    vault_shard_asks: &mut ShardAsks,
    channel_asks: &mut super::channel_asks::ChannelAsks,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    us: &str,
    local_peer: &str,
    file_id: String,
    reply: Option<tokio::sync::oneshot::Sender<super::VaultCardPress>>,
    db_path: &str,
    db_passphrase: &str,
) {
    let card = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|store| {
            let card = store.get_file_metadata(&file_id).ok().flatten()?;
            let linked = card.video_thumb.is_none().then(|| card_content_id(&store, &card)).flatten();
            Some((card, linked))
        });
    let Some((card, linked)) = card.filter(|(card, _)| card.context_type == "channel") else {
        return answer_press(reply, super::VaultCardPress::NotVaulted);
    };
    if let Some(cid) = linked {
        return answer_press(reply, super::VaultCardPress::Linked(cid));
    }
    let Some((sid, _)) = card.context_id.split_once(':') else {
        return answer_press(reply, super::VaultCardPress::NotVaulted);
    };
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let candidate = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir)
        .ok()
        .and_then(|cs| cs.card_candidate(&file_id, &super::resolver::resolve(&card.sender_id)).ok().flatten());
    if let Some(candidate) = candidate {
        let cid = candidate.manifest.content_id.clone();
        hollow_log!("[HOLLOW-VAULT] Card {file_id} downloads by the manifest {} handed it", candidate.source);
        note_heard_pull(&cid, &file_id, &candidate.source);
        answer_press(reply, super::VaultCardPress::Pulling(cid.clone()));
        Box::pin(handle_vault_download_file(
            server_states, pending_vault_downloads, vault_shard_asks, olm, crypto_store, mls,
            event_tx, ws_cmd_tx, ws_room_peers, bundle_keypair, us,
            sid.to_string(), cid, true, db_path, db_passphrase,
        ))
        .await;
        return;
    }
    let asked = ask_card_manifests(
        vault_shard_asks, channel_asks, ws_cmd_tx, ws_room_peers, server_states, local_peer, &card, db_path, db_passphrase,
    );
    // A double tap within the ask gap waits on the ask already out.
    let waiting = asked || vault_shard_asks.card_asks.get(&file_id).is_some_and(|ask| ask.at.elapsed() < CARD_ASK_GAP);
    if waiting {
        park_press(vault_shard_asks, &file_id, reply);
    } else {
        answer_press(reply, super::VaultCardPress::NotVaulted);
    }
}

/// A press on a video poster: a download of `cid` with no manifest of ours goes by the
/// candidate a poster of it holds, or asks for one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn poster_pressed(
    asks: &mut ShardAsks,
    channel_asks: &mut super::channel_asks::ChannelAsks,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_peer: &str,
    cid: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let vault_dir = crate::identity::data_dir().unwrap_or_default().join("vault");
    let Ok(cs) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) else { return };
    if cs.load_manifest(cid).ok().flatten().is_some() {
        return;
    }
    let posters = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .and_then(|store| store.posters_of_content(cid))
        .unwrap_or_default();
    for poster in &posters {
        let author = super::resolver::resolve(&poster.sender_id);
        if let Ok(Some(candidate)) = cs.card_candidate(&poster.file_id, &author)
            && candidate.manifest.content_id == cid
        {
            note_heard_pull(cid, &poster.file_id, &candidate.source);
            return;
        }
    }
    for poster in &posters {
        ask_card_manifests(asks, channel_asks, ws_cmd_tx, ws_room_peers, server_states, local_peer, poster, db_path, db_passphrase);
    }
}

#[cfg(test)]
mod keep_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::operations::CrdtPayload;
    use crate::crdt::testkeys::{keys, owned_state};
    use crate::vault::content_store::{ContentStore, StorageTier};

    /// Server "srv" owned by tag 1 (the local node), with `members` added.
    pub(super) fn server_with(members: &[&str], local_pledge: u64) -> (HashMap<String, ServerState>, String) {
        let (mut state, owner) = owned_state("srv", "S", 1);
        let mut ops = vec![CrdtPayload::StoragePledgeChanged { peer_id: owner.clone(), pledge_bytes: local_pledge }];
        ops.extend(members.iter().map(|id| CrdtPayload::MemberAdded {
            peer_id: id.to_string(),
            display_name: "m".into(),
            follow: None,
            ask: None,
        }));
        for payload in ops {
            let op = state.create_op(payload);
            state.apply_op(&op).unwrap();
        }
        (HashMap::from([("srv".to_string(), state)]), owner)
    }

    pub(super) fn temp_db() -> (crate::test_tmp::TestDir, String, String) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("vault.db").to_string_lossy().into_owned();
        (tmp, db, "ab".repeat(32))
    }

    /// H11, H14, V1-2: a shard lands only from a member of its server, only while we
    /// do not hold it, and only inside our pledge. A second writer used to replace
    /// the bytes (and their recorded hash) of any shard we held.
    #[test]
    fn authz_shard_write_needs_a_member_and_a_shard_we_lack() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let (bob, stranger) = (keys(2).1, keys(3).1);
        let (states, local) = server_with(&[&bob], 64);
        let cid = "c1".repeat(32);
        let refused = |who: &str, sid: &str, si: u16, bytes: u64| {
            shard_write_refused(&states, &cs, who, sid, &cid, si, &local, bytes, false, false)
        };
        assert_eq!(refused(&stranger, "srv", 0, 8), Some("not a member of the server"));
        assert_eq!(refused(&bob, "other-srv", 0, 8), Some("not a member of the server"));
        assert_eq!(refused(&bob, "srv", 0, 8), None);
        cs.store_shard("srv", &cid, 0, 0, 0, 8, StorageTier::Standard, b"realbyte").unwrap();
        assert_eq!(refused(&bob, "srv", 0, 8), Some("that shard is already held"));
        assert_eq!(refused(&bob, "srv", 1, 60), Some("our storage pledge for the server is full"));
        assert_eq!(refused(&bob, "srv", 1, 8), None);
        // A-R4: the id names files on our disk.
        for bad in ["C:\\a\\b\\c", "../../x", &"C1".repeat(32)] {
            assert_eq!(
                shard_write_refused(&states, &cs, &bob, "srv", bad, 1, &local, 8, false, false),
                Some("not a content id"),
                "A-R4: a shard under {bad:?} was taken",
            );
        }
    }

    /// A-V1: a streamed shard is judged by its real size at completion, against the
    /// pledge snapshotted when its stream registered.
    #[test]
    fn pledge_refused_counts_the_real_size() {
        assert!(!pledge_refused(0, u64::MAX, u64::MAX), "pledge 0 is no limit");
        assert!(!pledge_refused(64, 56, 8));
        assert!(pledge_refused(64, 56, 9));
        assert!(pledge_refused(64, u64::MAX, 1), "no overflow past the pledge");
    }

    /// A-V6: a shard is never replaced once held, so only the device we asked may
    /// answer, once, and only for the shard we asked it for.
    #[test]
    fn an_unasked_shard_response_is_dropped() {
        let cid = "c1".repeat(32);
        let mut asks = ShardAsks::default();
        assert!(!take_shard_ask(&mut asks, &cid, 0, "bob"), "A-V6: an answer nobody asked for was taken");
        stamp_shard_ask(&mut asks, &cid, 0, "bob", "us", None);
        assert!(!take_shard_ask(&mut asks, &cid, 0, "mallory"), "A-V6: another device answered for bob");
        assert!(!take_shard_ask(&mut asks, &cid, 1, "bob"), "A-V6: an answer for another shard was taken");
        assert!(take_shard_ask(&mut asks, &cid, 0, "bob"), "the device we asked was refused");
        assert!(!take_shard_ask(&mut asks, &cid, 0, "bob"), "A-V6: a second answer to one ask was taken");
        if let Some(old) = std::time::Instant::now().checked_sub(SHARD_ASK_TTL) {
            stamp_shard_ask(&mut asks, &cid, 2, "bob", "us", None);
            asks.asks.get_mut(&format!("{cid}:2")).unwrap().at = old;
            assert!(!take_shard_ask(&mut asks, &cid, 2, "bob"), "an expired ask was answered");
        }
        for si in 0..(MAX_SHARD_ASKS as u16 + 8) {
            stamp_shard_ask(&mut asks, &cid, si, "bob", "us", None);
        }
        assert_eq!(asks.asks.len(), MAX_SHARD_ASKS);
    }

    // ── HOL-SEC-117: a bad shard never blocks a download for good ──

    pub(super) fn manifest_for(cid: &str, k: u16, m: u16, shard_hashes: Vec<String>) -> crate::vault::pipeline::VaultManifest {
        crate::vault::pipeline::VaultManifest {
            content_id: cid.to_string(),
            encryption_key: "00".repeat(32),
            nonce: "00".repeat(12),
            original_size: 40,
            k,
            m,
            shard_count: k + m,
            file_name: "a.bin".into(),
            mime_type: "application/octet-stream".into(),
            storage_tier: "standard".into(),
            created_at: 1,
            creator_peer_id: "creator".into(),
            channel_id: "srv-general".into(),
            message_id: String::new(),
            shard_hashes,
        }
    }

    /// Once we hold its manifest, a shard lands only as the bytes the manifest names: a
    /// held shard is never replaced, so a wrong first copy refused the real one forever.
    #[test]
    fn a_shard_must_be_the_one_its_manifest_names() {
        let (tmp, db, pass) = temp_db();
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let ciphertext = b"the whole ciphertext".to_vec();
        let whole = crate::vault::content_store::content_id(&ciphertext);
        assert_eq!(shard_bytes_refused(&cs, &whole, 0, b"junk", false), None, "no manifest yet, nothing to judge by");
        cs.save_manifest("srv", "srv-general", &manifest_for(&whole, 0, 0, Vec::new())).unwrap();
        assert!(
            shard_bytes_refused(&cs, &whole, 0, b"junk", false).is_some(),
            "HOL-SEC-117: a replicated copy that is not the ciphertext was taken",
        );
        assert_eq!(shard_bytes_refused(&cs, &whole, 0, &ciphertext, false), None);

        let shards: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 8]).collect();
        let hashes = shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
        let erasure = "e1".repeat(32);
        cs.save_manifest("srv", "srv-general", &manifest_for(&erasure, 3, 2, hashes)).unwrap();
        assert!(
            shard_bytes_refused(&cs, &erasure, 1, &shards[2], false).is_some(),
            "HOL-SEC-117: another index's bytes were taken as shard 1",
        );
        assert_eq!(shard_bytes_refused(&cs, &erasure, 1, &shards[1], false), None);
        let legacy = "e2".repeat(32);
        cs.save_manifest("srv", "srv-general", &manifest_for(&legacy, 3, 2, Vec::new())).unwrap();
        assert_eq!(shard_bytes_refused(&cs, &legacy, 1, b"junk", false), None, "a manifest without hashes pins nothing");

        // While we pull the content, an unasked copy lands only as the bytes the manifest pins.
        assert!(
            shard_bytes_refused(&cs, &legacy, 1, b"junk", true).is_some(),
            "HOL-SEC-117 residual: an unpinned unasked copy was taken while we pull its content",
        );
        assert!(shard_bytes_refused(&cs, &"e3".repeat(32), 1, b"junk", true).is_some(), "no manifest pins nothing");
        assert_eq!(shard_bytes_refused(&cs, &erasure, 1, &shards[1], true), None, "a pinned copy still lands");
        assert!(shard_bytes_refused(&cs, &erasure, 1, &shards[2], true).is_some());
    }

    /// HOL-SEC-270: a manifest's creator pins whatever bytes it likes, so a pinned copy
    /// still lands only at the size the manifest's file makes of that shard.
    #[test]
    fn a_pinned_shard_larger_than_its_manifest_names_is_refused() {
        let (tmp, db, pass) = temp_db();
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let ciphertext = vec![7u8; 57];
        let whole = crate::vault::content_store::content_id(&ciphertext);
        cs.save_manifest("srv", "srv-general", &manifest_for(&whole, 0, 0, Vec::new())).unwrap();
        assert_eq!(
            shard_bytes_refused(&cs, &whole, 0, &ciphertext, false),
            Some("larger than the shard its manifest names"),
            "a replicated copy one byte past its file's ciphertext landed",
        );

        let erasure = "e4".repeat(32);
        let bound = manifest_for(&erasure, 3, 2, Vec::new()).shard_len_bound(1) as usize;
        let shards: Vec<Vec<u8>> = (0..5usize).map(|i| vec![i as u8; if i == 1 { bound + 1 } else { bound }]).collect();
        let hashes = shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
        cs.save_manifest("srv", "srv-general", &manifest_for(&erasure, 3, 2, hashes)).unwrap();
        for pulling in [false, true] {
            assert_eq!(
                shard_bytes_refused(&cs, &erasure, 1, &shards[1], pulling),
                Some("larger than the shard its manifest names"),
                "a pinned shard past its size landed",
            );
            assert_eq!(shard_bytes_refused(&cs, &erasure, 2, &shards[2], pulling), None, "a pinned shard at its size");
        }
    }

    /// HOL-SEC-270: a shard stream answering our pull may declare only the size its
    /// manifest names, on the stream lane and in what Dart's data channel lane asks.
    #[test]
    fn a_shard_stream_is_held_to_the_shard_our_pull_expects() {
        let max = super::super::file_handler::SHARD_STREAM_MAX;
        let cid = "c9".repeat(32);
        let manifest = manifest_for(&cid, 3, 2, Vec::new());
        let mut asks = ShardAsks::default();
        stamp_shard_ask(&mut asks, &cid, 1, "bob", "us", Some(&manifest));
        let bound = manifest.shard_len_bound(1);
        assert!(bound < 1024, "{bound}");
        assert_eq!(shard_stream_ceiling(&shard_stream_id(&cid, 1, "bob", "us"), "bob"), bound);
        assert_eq!(shard_stream_ceiling(&shard_stream_id(&cid, 1, "bob", "us"), "mallory"), max, "another device's stream");
        assert_eq!(shard_stream_ceiling(&shard_stream_id(&cid, 1, "bob", "sibling"), "bob"), max, "bob's stream to another device");
        assert_eq!(shard_stream_ceiling(&shard_stream_id(&cid, 2, "bob", "us"), "bob"), max, "a shard we never asked for");
        let ceiling = super::super::file_handler::stream_ceiling(
            &super::super::ws_stream_transfer::StreamKind::Shard { shard_index: 1 },
            &shard_stream_id(&cid, 1, "bob", "us"), "bob", "us",
            &HashMap::new(), &HashMap::new(), &HashMap::new(),
        );
        assert_eq!(ceiling, bound, "the stream lane took no bound from the ask");

        let unheld = "ca".repeat(32);
        stamp_shard_ask(&mut asks, &unheld, 0, "bob", "us", None);
        assert_eq!(shard_stream_ceiling(&shard_stream_id(&unheld, 0, "bob", "us"), "bob"), max, "a pull without its manifest");
        let mut huge = manifest_for(&"cb".repeat(32), 0, 0, Vec::new());
        huge.original_size = u64::MAX;
        stamp_shard_ask(&mut asks, &huge.content_id, 0, "bob", "us", Some(&huge));
        assert_eq!(shard_stream_ceiling(&shard_stream_id(&huge.content_id, 0, "bob", "us"), "bob"), max);
    }

    /// HOL-SEC-270: every shard pull that holds its manifest records the size its answer
    /// may carry (the repair pulls in swarm.rs and the download here).
    #[test]
    fn every_shard_pull_with_its_manifest_records_its_size() {
        let src = |file: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        let (swarm, ops) = (src("src/node/swarm.rs"), src("src/node/vault_ops.rs"));
        let ops = &ops[..ops.find("#[cfg(test)]\nmod tests").expect("the tests module")];
        let calls = |text: &str| text.match_indices("stamp_shard_ask(").map(|(at, _)| text[at..at + text[at..].find(';').unwrap()].to_string()).collect::<Vec<_>>();
        let swarm_calls = calls(&swarm);
        assert_eq!(swarm_calls.len(), 2, "{swarm_calls:?}");
        assert!(swarm_calls.iter().all(|c| c.ends_with("Some(manifest))")), "a repair pull records no size: {swarm_calls:?}");
        assert!(calls(ops).iter().any(|c| c.ends_with("Some(&manifest))")), "the download's pulls record no size");
    }

    /// V5-2: a shard send's temp stays in its folder whatever id a member stored the
    /// shard under (the stream id it is named by is hex), and a multi-byte id never panics
    /// the node.
    #[test]
    fn a_shard_send_temp_stays_in_its_folder() {
        let dir = std::path::Path::new("files");
        for cid in ["..\\..\\x", "../../x", "C:\\Users\\x\\Startup", "/etc/passwd", &format!("a{}", "é".repeat(40)), &"a1".repeat(32)] {
            let id = shard_stream_id(cid, 3, "holder", "asker");
            assert!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()), "the stream id of {cid:?} is {id:?}");
            for named in [cid, id.as_str()] {
                let temp = shard_send_temp(dir, named);
                assert_eq!(temp.parent(), Some(dir), "V5-2: the temp for {named:?} left its folder: {temp:?}");
                let name = temp.file_name().and_then(|n| n.to_str()).expect("a plain name");
                assert!(name.starts_with(".stream_shard_") && name.ends_with(".tmp"), "{name}");
                assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._".contains(&b)), "V5-2: {name:?} carries a path character");
            }
        }
    }

    /// Each transfer of a shard streams under its own id: another shard, sender or
    /// receiver is another id, and both ends derive the same one.
    #[test]
    fn each_shard_transfer_has_its_own_stream_id() {
        let cid = "ab".repeat(32);
        let id = shard_stream_id(&cid, 1, "alice", "bob");
        assert_eq!(id, shard_stream_id(&cid, 1, "alice", "bob"));
        for other in [
            shard_stream_id(&"cd".repeat(32), 1, "alice", "bob"),
            shard_stream_id(&cid, 2, "alice", "bob"),
            shard_stream_id(&cid, 1, "carol", "bob"),
            shard_stream_id(&cid, 1, "alice", "carol"),
            shard_stream_id(&cid, 1, "bob", "alice"),
            shard_stream_id(&cid, 1, "alic", "ebob"),
        ] {
            assert_ne!(id, other, "two transfers share a stream id");
        }
    }

    /// A pull waits for the content it asked a shard of, only while its ask is fresh.
    #[test]
    fn a_pull_waits_only_for_its_own_content() {
        let cid = "c1".repeat(32);
        let mut asks = ShardAsks::default();
        assert!(!pull_waiting(&asks, &cid));
        stamp_shard_ask(&mut asks, &cid, 3, "bob", "us", None);
        assert!(pull_waiting(&asks, &cid), "HOL-SEC-117 residual: a waiting pull was not seen");
        assert!(!pull_waiting(&asks, &"c2".repeat(32)), "another content's pull counted");
        assert!(!pull_waiting(&asks, &cid[..63]), "a prefix of the id counted");
        assert!(take_shard_ask(&mut asks, &cid, 3, "bob"));
        assert!(!pull_waiting(&asks, &cid), "an answered pull still waits");
        if let Some(old) = std::time::Instant::now().checked_sub(SHARD_ASK_TTL) {
            stamp_shard_ask(&mut asks, &cid, 0, "bob", "us", None);
            asks.asks.get_mut(&format!("{cid}:0")).unwrap().at = old;
            assert!(!pull_waiting(&asks, &cid), "an expired pull still waits");
        }
    }

    /// A rebuild sets aside each copy an unproven pin refutes (wherever it was filed),
    /// never deleting it, and uses the answer staged beside it; after a failed rebuild it
    /// deletes only the copies nothing vouches for. A replicated copy is judged by the
    /// content id itself and deleted at once.
    #[test]
    fn a_rebuild_deletes_the_copies_its_manifest_refutes() {
        let (tmp, db, pass) = temp_db();
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let shards: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 8]).collect();
        let cid = "e1".repeat(32);
        let key = |si: u16| crate::vault::content_store::shard_key(&cid, si);
        let pinned = manifest_for(&cid, 3, 2, shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect());
        cs.store_shard("srv", &cid, 0, 3, 2, 40, StorageTier::Standard, &shards[0]).unwrap();
        cs.store_shard("srv", &cid, 1, 3, 2, 40, StorageTier::Standard, b"planted").unwrap();
        // The shard key is global, so a copy filed under another server blocks this one too.
        cs.store_shard("other-srv", &cid, 2, 3, 2, 40, StorageTier::Standard, b"planted elsewhere").unwrap();
        let (packed, dropped) = gather_vault_shards(&cs, &pinned);
        assert_eq!(dropped, 0, "a pin no rebuild proved deleted a held copy");
        assert_eq!(packed[0].as_deref(), Some(&shards[0][..]));
        assert!(packed[1].is_none() && packed[2].is_none(), "a copy an unproven pin refutes was used");
        assert!(cs.has_shard(&key(1)).unwrap() && cs.has_shard(&key(2)).unwrap());
        // HOL-SEC-117: the answer we asked for stands in beside the refuted copy; staged
        // junk never does.
        cs.stage_shard(&cid, 1, &shards[1]).unwrap();
        cs.stage_shard(&cid, 2, b"staged junk").unwrap();
        let (packed, _) = gather_vault_shards(&cs, &pinned);
        assert_eq!(packed[1].as_deref(), Some(&shards[1][..]), "HOL-SEC-117: the staged answer was not used");
        assert!(packed[2].is_none(), "staged bytes the pin refutes were used");
        assert_eq!(drop_unpinned_shards(&cs, &pinned, &packed, &Default::default(), None), 0, "every copy left is pinned, so a failed rebuild is not theirs");
        cs.drop_staged(&cid, 5);

        let legacy = manifest_for(&cid, 3, 2, Vec::new());
        cs.store_shard("srv", &cid, 1, 3, 2, 40, StorageTier::Standard, b"planted again").unwrap();
        let (packed, dropped) = gather_vault_shards(&cs, &legacy);
        assert_eq!(dropped, 0, "an unpinned copy that is still the bytes we stored waits for a rebuild");
        assert_eq!(
            drop_unpinned_shards(&cs, &legacy, &packed, &Default::default(), None),
            3,
            "HOL-SEC-117: a failed rebuild kept the copies nothing vouches for",
        );
        assert!(!cs.has_shard(&key(0)).unwrap() && !cs.has_shard(&key(1)).unwrap() && !cs.has_shard(&key(2)).unwrap());

        let ciphertext = b"the whole ciphertext".to_vec();
        let whole = crate::vault::content_store::content_id(&ciphertext);
        cs.store_shard("srv", &whole, 0, 0, 0, 0, StorageTier::Standard, b"junk").unwrap();
        let (packed, dropped) = gather_vault_shards(&cs, &manifest_for(&whole, 0, 0, Vec::new()));
        assert_eq!((packed.len(), dropped), (1, 1), "HOL-SEC-117: a planted replicated copy survived");
    }

    /// One member's pledge stops nobody from working out where a file's shards are.
    #[test]
    fn a_members_pledge_breaks_no_download() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let others = ["m1", "m2", "m3", "m4", "m5"];
        let (mut states, us) = server_with(&others, 512 << 20);
        let state = states.get_mut("srv").unwrap();
        let op = state.create_op(CrdtPayload::StoragePledgeChanged { peer_id: "m1".into(), pledge_bytes: u64::MAX - (512 << 20) + 1 });
        state.apply_op(&op).unwrap();
        let cid = "c".repeat(64);
        let found = placements_for(&cs, &states, "srv", &cid);
        assert_eq!(found.len(), 5, "a shard has no holder");
        assert!(found.iter().all(|p| p.target_peer == us || p.target_peer == "m1"), "a holder that pledged nothing");
    }

    /// A file's creator writes its shards, their hashes and its manifest alike, so shards
    /// whose header names an absurd size pass every gate. The download fails; the node
    /// that tries it goes on.
    #[test]
    fn shards_claiming_an_absurd_size_fail_only_their_download() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let vault = tmp.path().join("vault");
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let (states, local) = server_with(&[], 0);
        let cid = "d".repeat(64);
        let shards: Vec<Vec<u8>> = crate::vault::erasure::encode(&[7; 90], 3, 2, &cid)
            .unwrap()
            .iter()
            .map(|packed| {
                let (mut meta, bytes) = crate::vault::erasure::unpack_shard(packed).unwrap();
                meta.total_data_size = u64::MAX;
                crate::vault::erasure::pack_shard(&meta, &bytes)
            })
            .collect();
        let pins = shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
        let mut manifest = manifest_for(&cid, 3, 2, pins);
        manifest.original_size = 4000;
        assert_eq!(manifest.shape_refused(), None, "the manifest is one a member may send");
        cs.save_manifest("srv", "srv-general", &manifest).unwrap();
        for (si, shard) in (0u16..).zip(&shards) {
            assert_eq!(shard_bytes_refused(&cs, &cid, si, shard, true), None, "no gate stops shard {si}");
            cs.store_shard("srv", &cid, si, 3, 2, 4000, StorageTier::Standard, shard).unwrap();
        }
        assert!(!matches!(
            local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass),
            Ok(LocalShards::Done(_))
        ));
    }

    /// A rebuild that fails on copies its manifest cannot vouch for deletes them and pulls
    /// afresh; replicated content with no copy here is pulled from a holder.
    #[test]
    fn a_failed_local_rebuild_pulls_afresh() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let vault = tmp.path().join("vault");
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let (states, local) = server_with(&[], 0);
        let ciphertext = b"an erasure-coded ciphertext long enough to split in three".to_vec();
        let cid = crate::vault::content_store::content_id(&ciphertext);
        let shards = crate::vault::erasure::encode(&ciphertext, 3, 2, &cid).unwrap();
        cs.save_manifest("srv", "srv-general", &manifest_for(&cid, 3, 2, Vec::new())).unwrap();
        for si in 0..2u16 {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        cs.store_shard("srv", &cid, 2, 3, 2, 0, StorageTier::Standard, b"planted").unwrap();
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert!(
            matches!(&planned, Ok(LocalShards::Need(ShardsToPull { have: 0, need: 3, missing, .. })) if missing.len() == 5),
            "HOL-SEC-117: a failed rebuild kept the copies nothing vouches for: {:?}",
            planned.as_ref().err(),
        );
        for si in 0..3u16 {
            assert!(!cs.has_shard(&crate::vault::content_store::shard_key(&cid, si)).unwrap());
        }

        let whole = "c3".repeat(32);
        cs.save_manifest("srv", "srv-general", &manifest_for(&whole, 0, 0, Vec::new())).unwrap();
        let planned = local_shards(&states, &vault, "srv", &whole, &local, &Default::default(), &db, &pass);
        assert!(
            matches!(&planned, Ok(LocalShards::Need(ShardsToPull { have: 0, need: 1, .. }))),
            "HOL-SEC-117: replicated content with no copy here is never pulled: {:?}",
            planned.as_ref().err(),
        );
    }

    /// A failed rebuild of a manifest that pins no hashes deletes the copies pulled or
    /// planted here and keeps the one we hold as a placement: other members pull it from us.
    #[test]
    fn a_failed_legacy_rebuild_keeps_the_copies_we_hold_for_others() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let vault = tmp.path().join("vault");
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let (states, local) = server_with(&[], 0);
        let ciphertext = b"an erasure-coded ciphertext long enough to split in three".to_vec();
        let cid = crate::vault::content_store::content_id(&ciphertext);
        let shards = crate::vault::erasure::encode(&ciphertext, 3, 2, &cid).unwrap();
        cs.save_manifest("srv", "srv-general", &manifest_for(&cid, 3, 2, Vec::new())).unwrap();
        let placements: Vec<_> = (0..5u16)
            .map(|si| crate::vault::placement::ShardPlacement {
                shard_index: si,
                target_peer: if si == 0 { local.clone() } else { format!("holder-{si}") },
                shard_key: crate::vault::content_store::shard_key(&cid, si),
            })
            .collect();
        cs.save_placements("srv", &cid, &placements).unwrap();
        for si in 0..2u16 {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        cs.store_shard("srv", &cid, 2, 3, 2, 0, StorageTier::Standard, b"planted").unwrap();
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        let held = |si: u16| cs.has_shard(&crate::vault::content_store::shard_key(&cid, si)).unwrap();
        assert!(held(0), "HOL-SEC-117 residual: a failed legacy rebuild deleted the copy we hold for others");
        assert!(!held(1) && !held(2), "the copies pulled or planted here were kept");
        assert!(
            matches!(&planned, Ok(LocalShards::Need(ShardsToPull { have: 1, need: 3, missing, .. })) if missing.len() == 4),
            "a failed rebuild must pull everything but our own copy: {:?}",
            planned.as_ref().err(),
        );
    }

    /// A holder whose answer was not the shard is not asked for that content again, and a
    /// download pulls afresh on its own only `MAX_VAULT_REPULLS` times.
    #[test]
    fn a_refuted_holder_is_skipped_and_fresh_pulls_are_capped() {
        let _g = super::super::resolver::test_lock();
        let (cid, other) = ("c1".repeat(32), "c2".repeat(32));
        let mut asks = ShardAsks::default();
        assert!(!holder_refuted(&asks, &cid, "mallory"));
        refute_holder(&mut asks, &cid, "mallory");
        assert!(holder_refuted(&asks, &cid, "mallory"), "HOL-SEC-117: a holder that answered with a wrong shard is asked again");
        assert!(!holder_refuted(&asks, &cid, "bob"));
        assert!(!holder_refuted(&asks, &other, "mallory"), "a wrong shard of one file says nothing of another");
        for _ in 0..MAX_VAULT_REPULLS {
            assert!(take_repull(&mut asks, &cid));
        }
        assert!(!take_repull(&mut asks, &cid), "HOL-SEC-117: a download pulls afresh without end");
        assert!(take_repull(&mut asks, &other), "another file's pulls are its own");
        for i in 0..(MAX_SHARD_ASKS + 8) {
            refute_holder(&mut asks, &format!("{i:064}"), "mallory");
        }
        assert!(asks.pulls.len() <= MAX_SHARD_ASKS, "the pull books are bounded");
    }

    /// H13: a restricted channel's file never enters the vault, whose manifest (and
    /// so the key) goes to the whole server.
    #[tokio::test]
    async fn authz_restricted_channel_file_never_enters_the_vault() {
        let _g = super::super::resolver::test_lock();
        let (mut states, local) = server_with(&[], 0);
        let state = states.get_mut("srv").unwrap();
        let op = state.create_op(CrdtPayload::ChannelVisibilityChanged {
            channel_id: "srv-general".into(),
            visibility: "admin".into(),
        });
        state.apply_op(&op).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
        // A real path: the refusal may lease the store, and a bare name lands in the crate dir.
        let (_tmp, db, pass) = temp_db();
        let (ended, mut answer) = tokio::sync::oneshot::channel();
        handle_vault_upload_file(
            &states, &tx, &HashMap::new(), &cmd_tx, &local,
            "srv".into(), "srv-general".into(), "a.txt".into(), "text/plain".into(), "m1".into(),
            vec![1, 2, 3], vec![0; 32], vec![0; 12], 3, "c".repeat(64), Some(ended), &db, &pass,
        ).await;
        assert!(
            matches!(rx.try_recv(), Ok(NetworkEvent::VaultUploadFailed { .. })),
            "a restricted channel's file was taken into the vault",
        );
        assert!(matches!(answer.try_recv(), Ok(Err(_))), "the send call was not told");
        tokio::task::yield_now().await;
        assert!(cmd_rx.try_recv().is_err(), "the upload went ahead anyway");
    }

    /// An upload whose shards this device cannot store (a full disk) sends nothing and
    /// says so to the call that waits: a video's post goes out only behind it.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // HOLLOW_DATA_DIR is process-global
    async fn an_upload_this_device_cannot_store_fails_before_anything_leaves() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let (states, local) = server_with(&[], 64);
        let cid = "c".repeat(64);
        // A folder where the one shard's file belongs.
        let vault = tmp.path().join("vault");
        let own = &crate::vault::content_store::content_id(db.as_bytes())[..16];
        let shard = crate::vault::content_store::shard_key(&cid, 0);
        std::fs::create_dir_all(vault.join(own).join("srv").join(format!("{shard}.shard"))).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
        let (ended, answer) = tokio::sync::oneshot::channel();
        handle_vault_upload_file(
            &states, &tx, &HashMap::new(), &cmd_tx, &local,
            "srv".into(), "srv-general".into(), "a.mp4".into(), "video/mp4".into(), "m1".into(),
            vec![1, 2, 3], vec![0; 32], vec![0; 12], 3, cid.clone(), Some(ended), &db, &pass,
        ).await;
        let why = answer.await.expect("the waiting call is answered").expect_err("an upload with no shard stored");
        assert!(why.starts_with("Failed to save the file: "), "the reason: {why}");
        assert!(matches!(rx.recv().await, Some(NetworkEvent::VaultUploadFailed { error, .. }) if error == why));
        assert!(cmd_rx.try_recv().is_err(), "the upload went on to the members");
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        assert!(cs.load_manifest(&cid).unwrap().is_none(), "a manifest of an upload nobody got stays");
    }

    /// An upload that fails after its shard is stored takes the shard with it: nobody will
    /// ever ask for it, and it counts against what this device pledged.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // HOLLOW_DATA_DIR is process-global
    async fn an_upload_that_fails_half_stored_leaves_no_shard() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let (states, local) = server_with(&[], 64);
        crate::node::at_rest::init(&db, &pass).unwrap();
        let sealed = crate::vault::pipeline::aes_encrypt(&[1, 2, 3]).unwrap();
        let cid = crate::vault::content_store::content_id(&sealed.ciphertext);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        store
            .conn_for_test()
            .execute_batch("CREATE TRIGGER stop BEFORE INSERT ON vault_manifests BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
            .unwrap();
        let (tx, _rx) = mpsc::channel(8);
        let (cmd_tx, _cmd_rx) = mpsc::channel(8);
        let (ended, answer) = tokio::sync::oneshot::channel();
        handle_vault_upload_file(
            &states, &tx, &HashMap::new(), &cmd_tx, &local,
            "srv".into(), "srv-general".into(), "a.mp4".into(), "video/mp4".into(), "m1".into(),
            sealed.ciphertext, sealed.key.to_vec(), sealed.nonce.to_vec(), 3, cid.clone(), Some(ended), &db, &pass,
        ).await;
        let why = answer.await.expect("the waiting call is answered").expect_err("an upload with no manifest");
        assert!(why.contains("disk full"), "SETUP the manifest is what failed: {why}");
        assert!(!cs.has_shard(&crate::vault::content_store::shard_key(&cid, 0)).unwrap(), "its shard stays");
        assert!(cs.load_placements(&cid).unwrap().is_empty(), "its placements stay");
        let kept = std::fs::read_dir(tmp.path().join("files")).map(|d| d.count()).unwrap_or(0);
        assert_eq!(kept, 0, "the video kept for it stays");
    }

    /// Nine members make 5 + 3 shards: with four holders here the rest is out of reach.
    #[test]
    fn an_upload_lands_only_when_what_is_here_rebuilds_it() {
        let members: Vec<String> = (0..9).map(|i| format!("m{i}")).collect();
        let plan = |count: usize, pledge: u64| {
            let pledges = members.iter().map(|m| (m.clone(), pledge)).collect();
            crate::vault::pipeline::prepare_upload(
                &[7; 4000], &"c".repeat(64), &[0; 32], &[0; 12], "a.pdf", "application/pdf", "ch", 4000, "m0", &members[..count], &pledges, "m1",
            ).unwrap()
        };
        let full = plan(9, 64);
        let holders: Vec<&str> = full.placements.iter().map(|p| p.target_peer.as_str()).collect();
        assert_eq!((full.manifest.k, holders.len()), (5, 8), "SETUP the shape of the upload");
        assert!(lands_whole(&full, |p| holders[..5].contains(&p)));
        assert!(!lands_whole(&full, |p| holders[..4].contains(&p)));
        assert!(!lands_whole(&plan(9, 0), |_| true), "a file placed on nobody landed");
        assert!(lands_whole(&plan(3, 64), |p| p == "m1"), "one whole copy is the file");
        assert!(!lands_whole(&plan(3, 0), |_| true), "whole copies placed on nobody landed");
    }

    /// The sender is told a file is out of reach only when it is: a copy kept whole here
    /// (a photo, or a send that saw the restriction) still reaches the members who can read.
    #[test]
    fn a_stopped_upload_says_lost_only_when_nobody_holds_the_file() {
        let _g = super::super::resolver::test_lock();
        let (_tmp, db, pass) = temp_db();
        let thumb = crate::node::VideoThumbRef {
            cid: "c1".repeat(32), ext: "mp4".into(), name: "clip.mp4".into(), size: 9, dur_ms: 9,
        };
        {
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            for (fid, mid, vthumb) in [("photo", "m-photo", None), ("doc", "m-doc", None), ("poster", "m-clip", Some(&thumb))] {
                store.insert_file_metadata(
                    fid, "x", "bin", "", 9, 0, false, None, None, Some(mid), "channel", "srv:general", "me", true, 1, vthumb, None, None,
                ).unwrap();
            }
            store.mark_file_complete("photo", "/kept/photo.bin").unwrap();
            store.mark_file_complete("poster", "/kept/poster.webp").unwrap();
        }
        let lost = |mid: &str, mime: &str| restricted_upload_error(mid, mime, &db, &pass) == UPLOAD_LOST;
        assert!(!lost("m-photo", "image/png"), "a photo the sender holds whole was called lost");
        assert!(lost("m-doc", "application/pdf"), "a file nobody holds was lost in silence");
        assert!(lost("m-clip", "video/mp4"), "a video's preview picture passed for the video");
        assert!(lost("m-unsent", "video/mp4"), "a video whose card is not out yet was lost in silence");
        assert!(!lost("m-unsent", "application/pdf"), "a send still under way keeps its own copy");
    }

    /// Every vault arm runs its gate; the unit tests above drive only the gates.
    #[test]
    fn vault_gates_stay_wired() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs");
        let swarm = std::fs::read_to_string(path).expect("read swarm.rs");
        let arm = |from: &str| {
            let start = swarm.find(from).unwrap_or_else(|| panic!("missing {from}"));
            let end = swarm[start + from.len()..].find("Ok(MessageEnvelope::").map_or(swarm.len(), |e| start + from.len() + e);
            swarm[start..end].to_string()
        };
        for (from, gate) in [
            ("Ok(MessageEnvelope::ShardStore { inner }) => {", "vault_ops::shard_write_refused("),
            ("Ok(MessageEnvelope::ShardResponse {", "vault_ops::shard_write_refused("),
            ("Ok(MessageEnvelope::ShardMigrate {", "vault_ops::shard_write_refused("),
            ("Ok(MessageEnvelope::ShardRequest {", "vault_ops::handle_shard_request("),
            ("Ok(MessageEnvelope::ShardStoreAck {", "placement_target("),
            ("Ok(MessageEnvelope::ShardDelete {", "vault_ops::handle_shard_delete("),
            ("Ok(MessageEnvelope::VaultManifestBroadcast {", "vault_ops::ingest_vault_manifest("),
        ] {
            assert!(arm(from).contains(gate), "swarm.rs: the Olm arm {from} skips {gate}");
        }
        for (file, text) in [("swarm.rs", swarm.as_str()), ("vault_ops.rs", include_str!("vault_ops.rs"))] {
            let raw = concat!(".storage_", "pledges");
            assert!(!text.contains(raw), "{file} reads a pledge past `pledges_by_member` and its cap");
        }
        let mls = &swarm[swarm.find("// -- Vault envelopes via MLS --").expect("the MLS vault arms")..];
        let mls = &mls[..mls.find("// -- Voice channel signaling --").expect("end of the MLS vault arms")];
        assert!(mls.contains("vault_ops::handle_shard_delete(") && mls.contains("vault_ops::ingest_vault_manifest("));
        assert!(!mls.contains("store_shard(") && !mls.contains("pending_shard_streams"), "an MLS arm writes shards again");

        assert!(swarm.contains("file_handler::drop_outlived_sends(&mut pending_webrtc_sends)"), "a send nobody reports ended stands for ever");
        let response = arm("Ok(MessageEnvelope::ShardResponse {");
        let asked = response.find("vault_ops::take_shard_ask(").expect("A-V6: the ShardResponse arm takes no ask");
        assert!(asked < response.find("if !found").expect("the found branch"), "A-V6: an unasked miss is heard before the ask check");
        let ops = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/vault_ops.rs"))
            .expect("read vault_ops.rs");
        let ops = &ops[..ops.find("#[cfg(test)]\nmod ").expect("the tests")];
        let body = |from: &str| {
            let body = &ops[ops.find(from).unwrap_or_else(|| panic!("missing {from}"))..];
            body[..body.find("\n}").expect("its end")].to_string()
        };
        let request = body("async fn handle_shard_request(");
        let judged = request.find("shard_serve_refused(").expect("a shard leaves ungated");
        assert!(judged < request.find("read_shard_unchecked(").expect("the held shard") && request.contains("own_copy_for("));
        assert!(body("fn shard_serve_refused(").contains("only_deleted_posts("), "a deleted post's held shard leaves");
        // The migration of a held shard is judged by the same gate.
        let moved = &swarm[swarm.find("for migration in &migrations {").expect("the migration")..];
        assert!(moved.find("vault_ops::shard_serve_refused(").expect("its gate") < moved.find("read_shard_unchecked(").expect("its shard"));
        let attached = body("fn attach_handed_manifests(");
        let judged = attached.find("message_deleted(").expect("a deleted post's manifest is handed over");
        assert!(judged < attached.find("manifest_to_hand(").expect("the manifest"));
        // A deleted post is told apart only for an asker the access gate let through.
        let whole = &swarm[swarm.find("HavenMessage::FileRequest { file_id, chunks, offset: _ } => {").expect("the whole-file arm")..];
        let entitled = whole.find("if !requester_is_member {").expect("the access gate");
        let withheld = whole.find("file_handler::withheld_from(").expect("a deleted post's file leaves whole");
        assert!(entitled < withheld && withheld < whole.find("servable_file_bytes(").expect("the read"));
        let answer = body("async fn answer_shard(");
        assert!(answer.contains("stream_shard("), "V5-2: a shard rides a stream named from the member's id");
        // "It comes" without the bytes would have the asker wait two minutes for them.
        let silent = answer.find("if admit == Some(ShardAdmit::Later) {").expect("a full share is answered");
        assert!(silent < answer.find("tell_shard(").expect("its answer"));
        // A stream on the relay already carries it, whichever lane a second one would take.
        assert!(answer.contains("shard.filter(|_| admit == Some(ShardAdmit::Start))"), "a shard on its way is sent again");
        // Our own files: judged again after the split, right before the bytes leave.
        let remade = body("async fn serve_remade(");
        let again = remade.find("if !matches!(judged(&wanted)").expect("remade shards leave unjudged");
        assert!(again < remade.find("answer_shard(").expect("their answer"));

        let plan_arm = &swarm[swarm.find("HavenMessage::RecoveryTransferPlan { plan_json } =>").expect("the plan arm")..];
        let plan_arm = &plan_arm[..plan_arm.find("_ => {}").expect("the plan arm's end")];
        assert!(plan_arm.contains("vault_ops::apply_recovery_plan("), "A-R4: the plan arm skips the plan's rules");
        let plan = &ops[ops.find("async fn apply_recovery_plan(").expect("the plan's rules")..];
        let plan = &plan[..plan.find("\n}").expect("their end")];
        let check = plan.find("is_content_id(&assignment.content_id)").expect("A-R4: a plan takes any content id");
        assert!(check < plan.find("pending_shard_streams.insert(").expect("its registration"), "A-R4: the id is checked too late");
        assert!(!plan.contains("clip_bytes(&assignment.content_id"), "A-R4: a temp is named from the plan's id");

        let mut sends = 0;
        for src in [swarm.as_str(), ops] {
            for request in src.split("= MessageEnvelope::ShardRequest {").skip(1) {
                let until_sent = &request[..request.find("send_encrypted_message(").expect("its send")];
                assert!(until_sent.contains("stamp_shard_ask("), "A-V6: a ShardRequest goes out with no ask recorded");
                sends += 1;
            }
        }
        assert_eq!(sends, 4, "every ShardRequest send site is scanned");

        let handler = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/file_handler.rs"),
        )
        .expect("read file_handler.rs");
        let done = &handler[handler.find("async fn handle_shard_stream_complete(").expect("the shard completion")..];
        let done = &done[..done.find("store_shard(").expect("its store")];
        assert!(done.contains("vault_ops::pledge_refused("), "A-V1: a streamed shard is stored past the pledge");
        assert!(done.contains("p.stream_id == request.id"), "a shard stream completes a transfer its id does not name");
        assert!(done.contains("p.sender == sender_peer"), "A-V6: any device completes a shard stream registered for another");

        assert!(done.contains("vault_ops::shard_bytes_refused("), "HOL-SEC-117: a streamed shard lands unchecked against its manifest");
        for from in [
            "Ok(MessageEnvelope::ShardStore { inner }) => {",
            "Ok(MessageEnvelope::ShardResponse {",
            "Ok(MessageEnvelope::ShardMigrate {",
        ] {
            let body = arm(from);
            let checked = body.find("vault_ops::shard_bytes_refused(").unwrap_or_else(|| panic!("HOL-SEC-117: {from} skips the manifest check"));
            assert!(checked < body.find("store_shard(").expect("its store"), "HOL-SEC-117: {from} checks the bytes after storing them");
            // Only an answer we asked for waits beside a held copy, and only once checked.
            match body.find("stage_shard(") {
                Some(staged) => assert!(from.contains("ShardResponse") && checked < staged, "{from} stages bytes it did not ask for or check"),
                None => assert!(!from.contains("ShardResponse"), "an answer we asked for no longer waits beside a contested copy"),
            }
        }
        let whole = &handler[handler.find("async fn handle_shard_stream_complete(").expect("the shard completion")..];
        let staged = whole.find("stage_shard(").expect("a streamed answer waits beside a contested copy");
        assert!(whole[..staged].contains("vault_ops::shard_bytes_refused(") && whole[..staged].contains("pss.asked && super::vault_ops::slot_contested("), "a streamed shard is staged unasked or unchecked");
        // A stream completion hands a failed rebuild to the fresh pull, which knows our placements.
        for (src, from, after_failure) in [
            (handler.as_str(), "async fn attempt_vault_reconstruction(", "vault_ops::holds_unpinned("),
            (ops, "fn local_shards(", "drop_unpinned_shards("),
        ] {
            let body = &src[src.find(from).expect("a rebuild site")..];
            let body = &body[..body.find("\n}").expect("its end")];
            let rebuild = body.find("rebuild_checked(").expect("its rebuild");
            let gathered = body.find("gather_vault_shards(").unwrap_or(usize::MAX);
            assert!(gathered < rebuild, "HOL-SEC-117: {from} rebuilds from copies its manifest refutes");
            assert!(body[rebuild..].contains(after_failure), "HOL-SEC-117: {from} keeps unvouched copies after a failed rebuild");
        }
        assert_eq!(
            swarm.matches("vault_ops::handle_vault_repull(").count(),
            2,
            "HOL-SEC-117: a shard completion's fresh pull is dropped on the floor",
        );
    }

    /// Every shard stream rides its own transfer's id, never the file's content id: the
    /// byte senders go through `stream_shard`, the recovery plan and every receive
    /// registration through `shard_stream_id`.
    #[test]
    fn shard_streams_ride_their_own_ids() {
        let read = |file: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).expect("read the source")
        };
        let swarm = read("src/node/swarm.rs");
        let ops = read("src/node/vault_ops.rs");
        let ops = &ops[..ops.find("#[cfg(test)]\nmod ").expect("the tests")];
        let handler = read("src/node/file_handler.rs");
        let handler = &handler[..handler.find("#[cfg(test)]").expect("the tests")];
        assert_eq!(
            [swarm.as_str(), ops, handler].iter().map(|s| s.matches("stream_to_peer_bytes(").count()).sum::<usize>(),
            2,
            "shard bytes stream past stream_shard, under an id of their own choosing",
        );
        let body = |src: &str, from: &str| {
            let body = &src[src.find(from).unwrap_or_else(|| panic!("missing {from}"))..];
            body[..body.find("\n}").expect("its end")].to_string()
        };
        for from in ["async fn handle_vault_upload_prepared(", "async fn handle_store_shard_on_peer("] {
            assert!(body(ops, from).contains("stream_shard("), "{from} streams a shard under another id");
        }
        assert_eq!(
            body(ops, "async fn apply_recovery_plan(").matches("shard_stream_id(").count(),
            2,
            "a recovery transfer streams, or is awaited, under another id",
        );
        let registrations: Vec<&str> = swarm.split("PendingShardStream {").skip(1).collect();
        assert_eq!(registrations.len(), 2, "every shard stream registration is scanned");
        for fields in registrations {
            let fields = &fields[..fields.find("});").expect("its end")];
            assert!(fields.contains("stream_id: vault_ops::shard_stream_id("), "a shard stream registration awaits another id");
        }
    }

    /// H15: a manifest carries the file's key and names the card it backs, so it lands
    /// only from the member it names as creator, never over another creator's, and
    /// relinks only that creator's own card.
    #[test]
    fn authz_vault_manifest_lands_only_from_its_creator() {
        let _g = super::super::resolver::test_lock();
        let (_tmp, db, pass) = temp_db();
        let (bob, mallory) = (keys(2).1, keys(3).1);
        let (states, _) = server_with(&[&bob, &mallory], 0);
        let manifest = |cid: &str, creator: &str, mid: &str| {
            serde_json::to_string(&crate::vault::pipeline::VaultManifest {
                content_id: cid.to_string(),
                encryption_key: "00".repeat(32),
                nonce: "00".repeat(12),
                original_size: 4,
                k: 0,
                m: 0,
                shard_count: 0,
                file_name: "a.png".into(),
                mime_type: "image/png".into(),
                storage_tier: "standard".into(),
                created_at: 1,
                creator_peer_id: creator.to_string(),
                channel_id: "srv-general".into(),
                message_id: mid.to_string(),
                shard_hashes: Vec::new(),
            })
            .unwrap()
        };
        let store = || crate::storage::MessageStore::open(&db, &pass).unwrap();
        store().insert_file_metadata(
            "f-bob", "a.png", "png", "image/png", 4, 0, true, None, None, Some("m-bob"),
            "channel", "srv:srv-general", &bob, false, 1, None, None, None,
        ).unwrap();
        let home = |cid: &str| {
            ContentStore::open(&db, &pass, std::path::Path::new("unused")).unwrap().manifest_home(cid).unwrap()
        };
        let (bob_cid, evil_cid) = ("b".repeat(64), "e".repeat(64));

        ingest_vault_manifest(&states, "", &mallory, "srv", "srv-general", &manifest(&bob_cid, &bob, "m-bob"), &db, &pass);
        assert_eq!(home(&bob_cid), None, "a manifest naming another creator");
        ingest_vault_manifest(&states, "", &bob, "srv", "srv-general", &manifest(&bob_cid, &bob, "m-bob"), &db, &pass);
        assert_eq!(home(&bob_cid).map(|h| h.2), Some(bob.clone()));
        assert_eq!(store().get_content_id_for_file("f-bob").unwrap(), Some(bob_cid.clone()));

        ingest_vault_manifest(&states, "", &mallory, "srv", "srv-general", &manifest(&bob_cid, &mallory, ""), &db, &pass);
        assert_eq!(home(&bob_cid).map(|h| h.2), Some(bob.clone()), "another creator's manifest replaced");
        ingest_vault_manifest(&states, "", &mallory, "srv", "srv-general", &manifest(&evil_cid, &mallory, "m-bob"), &db, &pass);
        assert_eq!(store().get_content_id_for_file("f-bob").unwrap(), Some(bob_cid.clone()), "Bob's card relinked");
        ingest_vault_manifest(&states, "", &mallory, "srv", "srv-general", &manifest("..\\..\\x", &mallory, ""), &db, &pass);
        assert_eq!(home("..\\..\\x"), None, "a content id that is not a hash");
    }

    /// HOL-SEC-270: a download pulls the shards a manifest names, so a manifest for a
    /// file over the send limit, or with a shard count no upload makes, never lands, even
    /// from its own creator.
    #[test]
    fn a_vault_manifest_over_the_send_limit_never_lands() {
        let _g = super::super::resolver::test_lock();
        let (_tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, _) = server_with(&[&bob], 0);
        let home = |cid: &str| {
            ContentStore::open(&db, &pass, std::path::Path::new("unused")).unwrap().manifest_home(cid).unwrap()
        };
        let limit = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE;
        let shaped = |tag: char, size: u64, k: u16, m: u16, count: u16| {
            let cid = tag.to_string().repeat(64);
            let json = serde_json::to_string(&crate::vault::pipeline::VaultManifest {
                content_id: cid.clone(),
                encryption_key: "00".repeat(32),
                nonce: "00".repeat(12),
                original_size: size,
                k,
                m,
                shard_count: count,
                file_name: "big.mkv".into(),
                mime_type: "video/x-matroska".into(),
                storage_tier: "standard".into(),
                created_at: 1,
                creator_peer_id: bob.clone(),
                channel_id: "srv-general".into(),
                message_id: String::new(),
                shard_hashes: Vec::new(),
            })
            .unwrap();
            (cid, json)
        };
        for (tag, size, k, m, count, why) in [
            ('a', limit + 1, 0, 0, 0, "a replicated file over the limit"),
            ('b', limit + 1, 3, 2, 5, "an erasure-coded file over the limit"),
            ('c', 1000, 3, 2, 9, "a shard count that is not k + m"),
            ('d', 1000, 0, 5, 5, "parity with no data shards"),
            ('e', 1000, 200, 50, 250, "more shards than any upload makes"),
        ] {
            let (cid, json) = shaped(tag, size, k, m, count);
            ingest_vault_manifest(&states, "", &bob, "srv", "srv-general", &json, &db, &pass);
            assert_eq!(home(&cid), None, "a manifest landed with {why}");
        }
        let (cid, json) = shaped('f', limit, 3, 2, 5);
        ingest_vault_manifest(&states, "", &bob, "srv", "srv-general", &json, &db, &pass);
        assert!(home(&cid).is_some(), "a manifest at the send limit was refused");
    }

    // ── x2-vault: manifests handed over by channel sync ──

    /// A card `fid` of post `mid` by `author` in srv-general, a poster of `video` when given.
    pub(super) fn card_in(store: &crate::storage::MessageStore, fid: &str, mid: &str, author: &str, img: bool, video: Option<&crate::node::VideoThumbRef>) {
        store.insert_file_metadata(
            fid, "a.pdf", "pdf", "application/pdf", 40, 0, img, None, None, Some(mid),
            "channel", "srv:srv-general", author, false, 1, video, None, None,
        ).unwrap();
    }

    fn handed(cid: &str, creator: &str, mid: &str) -> crate::vault::pipeline::VaultManifest {
        crate::vault::pipeline::VaultManifest {
            creator_peer_id: creator.to_string(),
            message_id: mid.to_string(),
            ..manifest_for(cid, 0, 0, Vec::new())
        }
    }

    /// A committed card of post `mid` by `author` for `bytes`, in srv-general.
    pub(super) fn real_card(store: &crate::storage::MessageStore, author: &str, mid: &str, bytes: &[u8]) -> String {
        let sha = super::super::file_commit::sha256_hex(bytes);
        let fid = super::super::file_commit::file_id_for(&super::super::file_commit::FileCommit {
            author, mid, size: bytes.len() as u64, sha256: &sha, name: "a.pdf", ext: "pdf", vthumb: None,
        });
        card_in(store, &fid, mid, author, false, None);
        fid
    }

    /// `bytes` sealed as a replicated vault file of post `mid` by `creator`: its manifest
    /// and the one shard that rebuilds it.
    fn sealed(bytes: &[u8], creator: &str, mid: &str) -> (crate::vault::pipeline::VaultManifest, Vec<Option<Vec<u8>>>) {
        let sealed = crate::vault::pipeline::aes_encrypt(bytes).unwrap();
        let cid = crate::vault::content_store::content_id(&sealed.ciphertext);
        let manifest = crate::vault::pipeline::VaultManifest {
            encryption_key: hex::encode(sealed.key),
            nonce: hex::encode(sealed.nonce),
            original_size: bytes.len() as u64,
            ..handed(&cid, creator, mid)
        };
        (manifest, vec![Some(sealed.ciphertext)])
    }

    /// The manifest `m` handed over with card `fid` by member `source` on a page of
    /// srv-general, as a landed page hears it.
    #[allow(clippy::too_many_arguments)]
    fn hand_from(store: &crate::storage::MessageStore, states: &HashMap<String, ServerState>, local: &str, fid: &str, m: &crate::vault::pipeline::VaultManifest, source: &str, db: &str, pass: &str) {
        if channel_refuses_handover(states.get("srv").unwrap(), &super::super::resolver::resolve(local), "srv-general").is_some() {
            return;
        }
        let json = serde_json::to_string(m).unwrap();
        hear_handed_manifests(store, "srv", "srv-general", source, &[(fid.to_string(), m.message_id.clone(), json)], db, pass);
    }

    fn hand(store: &crate::storage::MessageStore, states: &HashMap<String, ServerState>, local: &str, fid: &str, m: &crate::vault::pipeline::VaultManifest, db: &str, pass: &str) {
        hand_from(store, states, local, fid, m, "hander", db, pass);
    }

    /// The download of `cid` goes by card `fid`'s candidate naming it, as a press on the
    /// card starts it.
    fn pull_by(cs: &ContentStore, fid: &str, cid: &str) -> (crate::vault::pipeline::VaultManifest, Option<HeardPull>) {
        let source = cs.card_candidates(fid).unwrap().into_iter().find(|c| c.manifest.content_id == cid).expect("a candidate").source;
        note_heard_pull(cid, fid, &source);
        download_manifest(cs, cid).unwrap().unwrap()
    }

    /// Nobody signs a manifest, so one handed over by sync is kept only where it fits
    /// what its card's author signed: their post, their channel, a committed card id, the
    /// poster's own video, and never a restricted channel or a card already linked.
    #[test]
    fn a_handed_manifest_must_fit_the_card_its_author_signed() {
        let _g = super::super::resolver::test_lock();
        let (_tmp, db, pass) = temp_db();
        let (bob, mallory) = (keys(2).1, keys(3).1);
        let (mut states, local) = server_with(&[&bob, &mallory], 0);
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let committed = "f".repeat(64);
        let (cid, other) = ("c".repeat(64), "d".repeat(64));
        let video = crate::node::VideoThumbRef { cid: cid.clone(), ext: "mp4".into(), name: "v.mp4".into(), size: 40, dur_ms: 1 };
        card_in(&store, &committed, "m-bob", &bob, false, None);
        card_in(&store, &"a".repeat(64), "m-pic", &bob, true, None);
        card_in(&store, &"b".repeat(64), "m-vid", &bob, true, Some(&video));
        card_in(&store, "legacy-id", "m-old", &bob, false, None);
        let card = |fid: &str| store.get_file_metadata(fid).unwrap().unwrap();
        let refused = |fid: &str, card_cid: Option<&str>, m: &crate::vault::pipeline::VaultManifest| {
            handed_manifest_refused("srv", "srv-general", &card(fid), card_cid, m)
        };
        assert_eq!(refused(&committed, None, &handed(&cid, &bob, "m-bob")), None);
        assert_eq!(refused(&"b".repeat(64), None, &handed(&cid, &bob, "m-vid")), None, "a poster's own video");
        assert_eq!(refused(&"a".repeat(64), None, &handed(&cid, &bob, "m-pic")), None, "a vaulted picture's save from the vault");
        assert!(refused(&committed, None, &handed(&cid, &mallory, "m-bob")).is_some(), "another creator than the author");
        assert!(refused(&committed, None, &handed(&cid, &bob, "m-other")).is_some(), "another post");
        assert!(refused(&committed, Some(&other), &handed(&cid, &bob, "m-bob")).is_some(), "a card naming other content");
        assert!(refused(&committed, Some(&cid), &handed(&cid, &bob, "m-bob")).is_some(), "a card already linked");
        assert!(refused(&"b".repeat(64), None, &handed(&other, &bob, "m-vid")).is_some(), "not the poster's video");
        assert!(refused("legacy-id", None, &handed(&cid, &bob, "m-old")).is_some(), "a card id committing to nothing");
        let elsewhere = crate::vault::pipeline::VaultManifest { channel_id: "srv-other".into(), ..handed(&cid, &bob, "m-bob") };
        assert!(refused(&committed, None, &elsewhere).is_some(), "another channel");
        let huge = crate::vault::pipeline::VaultManifest {
            original_size: crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1, ..handed(&cid, &bob, "m-bob")
        };
        assert!(refused(&committed, None, &huge).is_some(), "a shape no upload makes");
        let state = states.get("srv").unwrap().clone();
        assert_eq!(channel_refuses_handover(&state, &local, "srv-general"), None);
        assert!(channel_refuses_handover(&state, &keys(9).1, "srv-general").is_some(), "a server we are not in");
        assert!(channel_refuses_handover(&state, &local, "srv-gone").is_some(), "a channel we do not know");
        let ch = states.get_mut("srv").unwrap().channels.get_mut("srv-general").unwrap();
        ch.visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        assert_eq!(
            channel_refuses_handover(states.get("srv").unwrap(), &local, "srv-general"),
            Some("a restricted channel's files are never vaulted"),
        );
        let swarm = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs")).unwrap();
        assert!(swarm.contains("vault_ops::hear_handed_manifests_off_loop("), "a landed page hears its manifests unjudged");
    }

    /// The responder's half of "restricted channels are never vaulted": its sync answer
    /// carries no manifest for one, and the arm asks before it builds the page.
    #[test]
    fn a_restricted_channels_sync_answer_hands_no_manifest() {
        let _g = super::super::resolver::test_lock();
        let (mut states, _) = server_with(&[], 0);
        assert!(hands_manifests_in(states.get("srv"), "srv-general"));
        assert!(!hands_manifests_in(states.get("srv"), "srv-gone"), "a channel we do not know");
        assert!(!hands_manifests_in(None, "srv-general"), "a server we do not hold");
        states.get_mut("srv").unwrap().channels.get_mut("srv-general").unwrap().visibility =
            crate::crdt::server_state::ChannelVisibility::ModeratorPlus;
        assert!(!hands_manifests_in(states.get("srv"), "srv-general"), "a restricted channel's answer handed manifests");

        let swarm = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs")).unwrap();
        let arm = &swarm[swarm.find("HavenMessage::ChannelSyncRequest { server_id, channel_id,").expect("the responder arm")..];
        let arm = &arm[..arm.find("HavenMessage::DmSyncRequest").expect("its end")];
        let judged = arm.find("let hand_manifests = vault_ops::hands_manifests_in(server_states.get(&server_id), &channel_id);");
        let built = arm.find("hand_manifests,\n");
        assert!(judged.is_some() && built.is_some() && judged < built, "the sync responder hands manifests unjudged");
        assert!(arm.find("sync_partner(").is_some_and(|p| Some(p) < judged), "manifests are judged before the asker is");
    }

    /// F1: hearing a manifest writes nothing to its card, whose Download names no content
    /// until a rebuild THAT card accepts links it and keeps the manifest as ours.
    #[test]
    fn a_handed_manifest_links_its_card_only_once_the_card_accepts_the_file() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![2u8; 40];
        let fid = real_card(&store, &bob, "m-bob", &bytes);
        let (manifest, packed) = sealed(&bytes, &bob, "m-bob");
        let cid = manifest.content_id.clone();
        hand(&store, &states, &local, &fid, &manifest, &db, &pass);
        assert_eq!(store.get_content_id_for_file(&fid).unwrap(), None, "hearing a manifest linked its card");
        assert_eq!(cs.heard_content_of_card(&fid).unwrap().as_deref(), Some(cid.as_str()), "the card kept no candidate");
        assert!(download_manifest(&cs, &cid).unwrap().is_none(), "a download no press on the card started went by its candidate");
        let (by, heard) = pull_by(&cs, &fid, &cid);
        assert_eq!(heard.as_ref().map(|h| h.fid.as_str()), Some(fid.as_str()));
        assert_eq!(rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass).ok(), Some(bytes));
        assert_eq!(store.get_content_id_for_file(&fid).unwrap().as_deref(), Some(cid.as_str()), "the proven card stays unlinked");
        assert!(cs.load_manifest(&cid).unwrap().is_some(), "the proven manifest was not kept as ours");
        assert_eq!(cs.heard_content_of_card(&fid).unwrap(), None, "a proven card keeps its candidates");
        assert_eq!(heard_pull(&cid), None, "the download still goes by a candidate");
    }

    /// One handover with a wrong content id never keeps the right one out: a member's
    /// newer handover replaces its own older one.
    #[test]
    fn rr_x2v_one_wrong_handover_never_keeps_the_right_one_out() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![2u8; 40];
        let bob_fid = real_card(&store, &bob, "m-bob", &bytes);
        let (right, packed) = sealed(&bytes, &bob, "m-bob");
        let wrong = handed(&"e".repeat(64), &bob, "m-bob");
        hand(&store, &states, &local, &bob_fid, &wrong, &db, &pass);
        hand(&store, &states, &local, &bob_fid, &right, &db, &pass);
        assert_eq!(cs.card_candidates(&bob_fid).unwrap().len(), 1, "a member's two handovers both stand");
        assert_eq!(cs.heard_content_of_card(&bob_fid).unwrap().as_deref(), Some(right.content_id.as_str()), "one wrong handover kept the right one out");
        let (by, heard) = pull_by(&cs, &bob_fid, &right.content_id);
        assert!(rebuild_checked(&cs, &right.content_id, &by, heard.as_ref(), &packed, &db, &pass).is_ok());
        assert_eq!(store.get_content_id_for_file(&bob_fid).unwrap().as_deref(), Some(right.content_id.as_str()));
    }

    /// A handover naming the content of ANOTHER file (Carol's) for Bob's card never breaks
    /// Carol's download nor her card's own candidate: Bob's candidate is tried for Bob's
    /// card alone, which refuses Carol's bytes, and it goes.
    #[test]
    fn rr_x2v_a_handover_never_breaks_another_files_download() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (bob, carol, mallory) = (keys(2).1, keys(3).1, keys(4).1);
        let (states, local) = server_with(&[&bob, &carol, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let carol_bytes = vec![4u8; 40];
        let bob_fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let carol_fid = real_card(&store, &carol, "m-carol", &carol_bytes);
        let (carols, packed) = sealed(&carol_bytes, &carol, "m-carol");
        let cid = carols.content_id.clone();
        hand(&store, &states, &local, &carol_fid, &carols, &db, &pass);
        let claim = crate::vault::pipeline::VaultManifest { creator_peer_id: bob.clone(), message_id: "m-bob".into(), ..carols.clone() };
        hand_from(&store, &states, &local, &bob_fid, &claim, &mallory, &db, &pass);
        assert_eq!(store.get_content_id_for_file(&bob_fid).unwrap(), None, "a handover linked a card to another file");
        assert_eq!(cs.heard_content_of_card(&carol_fid).unwrap().as_deref(), Some(cid.as_str()), "a claim on Bob's card dropped Carol's");
        // Carol's own manifest, from Carol, links her card, and her file downloads.
        let own = serde_json::to_string(&carols).unwrap();
        ingest_vault_manifest(&states, &local, &carol, "srv", "srv-general", &own, &db, &pass);
        assert_eq!(store.get_content_id_for_file(&carol_fid).unwrap().as_deref(), Some(cid.as_str()), "SETUP Carol's card names her content");
        assert_eq!(cs.heard_content_of_card(&carol_fid).unwrap(), None, "Carol's card asks on beside her own manifest");
        assert_eq!(rebuild_checked(&cs, &cid, &carols, None, &packed, &db, &pass).ok(), Some(carol_bytes.clone()));
        // Bob's candidate, tried for Bob's card, proves nothing and goes; Carol keeps hers.
        let (by, heard) = pull_by(&cs, &bob_fid, &cid);
        assert!(matches!(rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass), Err(RebuildFailed::File(_))));
        assert_eq!(cs.heard_content_of_card(&bob_fid).unwrap(), None, "a candidate its card refused stays");
        assert_eq!(store.get_content_id_for_file(&carol_fid).unwrap().as_deref(), Some(cid.as_str()), "Bob's claim unlinked Carol's card");
        assert_eq!(cs.load_manifest(&cid).unwrap().unwrap().creator_peer_id, carol, "Bob's claim replaced Carol's manifest");
    }

    /// The right key to another card's file proves nothing for this card: Mallory, who can
    /// read Carol's manifest, hands its key for Bob's card; the rebuild gives Carol's bytes,
    /// Bob's card refuses them, the handover goes and nothing is linked or kept.
    #[test]
    fn a_handed_key_to_another_file_is_refused_by_the_card() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bob_fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let (carols, packed) = sealed(&[4u8; 40], &bob, "m-bob");
        hand(&store, &states, &local, &bob_fid, &carols, &db, &pass);
        let cid = carols.content_id.clone();
        let (by, heard) = pull_by(&cs, &bob_fid, &cid);
        assert!(matches!(rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass), Err(RebuildFailed::File(_))));
        assert_eq!(store.get_content_id_for_file(&bob_fid).unwrap(), None, "a card was linked to bytes it does not commit to");
        assert!(cs.load_manifest(&cid).unwrap().is_none(), "a manifest its card refused was kept as ours");
        assert_eq!(cs.heard_content_of_card(&bob_fid).unwrap(), None, "a manifest its card refused stays heard");
    }

    /// A bad shard is the holder's fault, never the handed manifest's: the rebuild asks for
    /// the shards again and the manifest stays. A wrong key, proven on the right content,
    /// is the manifest's: it goes.
    #[test]
    fn a_bad_shard_never_drops_an_honest_handed_manifest() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![2u8; 40];
        let fid = real_card(&store, &bob, "m-bob", &bytes);
        let (manifest, packed) = sealed(&bytes, &bob, "m-bob");
        let cid = manifest.content_id.clone();
        hand(&store, &states, &local, &fid, &manifest, &db, &pass);
        let pull = HeardPull { fid: fid.clone(), source: "hander".into() };
        let junk = vec![Some(vec![9u8; packed[0].as_ref().unwrap().len()])];
        assert!(matches!(rebuild_checked(&cs, &cid, &manifest, Some(&pull), &junk, &db, &pass), Err(RebuildFailed::Shards(_))));
        assert_eq!(cs.heard_content_of_card(&fid).unwrap().as_deref(), Some(cid.as_str()), "a bad shard dropped an honest manifest");
        let wrong_key = crate::vault::pipeline::VaultManifest { encryption_key: "11".repeat(32), ..manifest.clone() };
        assert!(matches!(rebuild_checked(&cs, &cid, &wrong_key, Some(&pull), &packed, &db, &pass), Err(RebuildFailed::File(_))));
        assert_eq!(cs.heard_content_of_card(&fid).unwrap(), None, "a key proven wrong stayed");
    }

    /// F3: name, extension, type, time and tier of a handed manifest are the card's, not
    /// the sender's (the cache file's extension comes from the name).
    #[test]
    fn a_handed_manifest_takes_its_name_and_type_from_the_card() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let cid = "c".repeat(64);
        let lie = crate::vault::pipeline::VaultManifest {
            file_name: "run.exe".into(), mime_type: "application/x-msdownload".into(),
            created_at: i64::MAX / 2, storage_tier: "permanent".into(), ..handed(&cid, &bob, "m-bob")
        };
        hand(&store, &states, &local, &fid, &lie, &db, &pass);
        let kept = cs.card_candidates(&fid).unwrap().remove(0).manifest;
        assert_eq!((kept.file_name.as_str(), kept.mime_type.as_str()), ("a.pdf", "application/pdf"), "the sender named the file");
        assert_eq!(crate::vault::pipeline::ext_from_filename(&kept.file_name), "pdf");
        assert_eq!((kept.created_at, kept.storage_tier.as_str()), (1, "standard"), "the sender set its age or tier");

        let video = crate::node::VideoThumbRef { cid: "d".repeat(64), ext: "mp4".into(), name: "clip.mp4".into(), size: 40, dur_ms: 1 };
        card_in(&store, &"b".repeat(64), "m-vid", &bob, true, Some(&video));
        hand(&store, &states, &local, &"b".repeat(64), &crate::vault::pipeline::VaultManifest { file_name: "x.html".into(), ..handed(&video.cid, &bob, "m-vid") }, &db, &pass);
        let poster = cs.card_candidates(&"b".repeat(64)).unwrap().remove(0).manifest;
        assert_eq!((poster.file_name.as_str(), poster.mime_type.as_str()), ("clip.mp4", "video/mp4"));
    }

    /// F4, N8: a handed manifest goes with its card: a deleted post (by its deletion record
    /// or, from sync, by its hidden mark alone), an expired card, a server we left, a card
    /// past the server's retention.
    #[test]
    fn handed_manifests_go_with_their_card_and_server() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (mut states, _) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let now = 2_000_000_000i64;
        let card = |n: u8, mid: &str, at: i64| {
            let fid = format!("{n}").repeat(64);
            store.insert_file_metadata(
                &fid, "a.pdf", "pdf", "application/pdf", 40, 0, false, None, None, Some(mid),
                "channel", "srv:srv-general", &bob, false, at, None, None, None,
            ).unwrap();
            cs.hear_manifest(&fid, "hander", &bob, "srv", "srv-general", &handed(&format!("{n}").repeat(64).replace('0', "a"), &bob, mid), 0).unwrap();
            fid
        };
        let (live, hidden, expired, old) = (card(1, "m-1", now), card(2, "m-2", now), card(3, "m-3", now), card(4, "m-4", now - 400 * 86400));
        let synced = card(5, "m-5", now);
        store.insert_channel_message("srv", "srv-general", &bob, "x", false, 1, None, None, Some("m-2"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        assert!(store.hide_channel_message("m-2", 2, None, None, crate::storage::messages::StampLimit::stored_now()).unwrap());
        store.insert_channel_message("srv", "srv-general", &bob, "y", false, 1, None, None, Some("m-5"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        assert!(cs.heard_content_of_card(&synced).unwrap().is_some(), "SETUP");
        store.set_channel_message_hidden("m-5", 3).unwrap();
        cs.mark_file_expired(&expired, now).unwrap();
        assert_eq!(cs.heard_content_of_card(&hidden).unwrap(), None, "a deleted post's card names handed content");
        assert_eq!(cs.heard_content_of_card(&synced).unwrap(), None, "a post sync hid keeps its card's handed content");
        assert_eq!(cs.heard_content_of_card(&expired).unwrap(), None, "an expired card names handed content");
        assert!(cs.heard_content_of_card(&old).unwrap().is_some());

        // Files are kept 365 days unless the server says otherwise.
        assert_eq!(sweep_heard_manifests(&cs, &states, now), 4, "the sweep left a dead handed manifest");
        // A deleted post's candidate loses the file's key and goes on naming its content.
        let kept = |fid: &str| {
            let conn = store.conn_for_test();
            conn.query_row("SELECT manifest_json FROM vault_heard_manifests WHERE file_id = ?1", [fid], |r| r.get::<_, String>(0)).ok()
        };
        for fid in [&hidden, &synced] {
            assert_eq!(kept(fid).as_deref(), Some(""), "a deleted post's candidate: its key, its content");
            assert_eq!(cs.cards_heard_for(&fid.replace('0', "a")).unwrap(), std::slice::from_ref(fid));
        }
        assert_eq!((kept(&expired), kept(&old)), (None, None), "a candidate outlived its file");
        assert_eq!(sweep_heard_manifests(&cs, &states, now), 0, "a second sweep");
        store.conn_for_test().execute_batch("UPDATE channel_messages SET hidden_at = NULL; DELETE FROM message_deletions").unwrap();
        assert!(cs.card_candidate(&synced, &bob).unwrap().is_none(), "a candidate without its manifest was handed out");
        store.conn_for_test().execute_batch("UPDATE channel_messages SET hidden_at = 3").unwrap();
        assert!(cs.heard_content_of_card(&live).unwrap().is_some(), "the sweep took a live one");
        assert_eq!(cs.heard_content_of_card(&old).unwrap(), None, "a card past retention kept its handed manifest");
        states.clear();
        assert_eq!(sweep_heard_manifests(&cs, &states, now), 1, "a server we left kept its handed manifests");
        assert!([&live, &hidden, &synced].iter().all(|fid| kept(fid).is_none()), "a server we left kept its handed cards");
    }

    /// F6: handed manifests ride inside the page budget: the ones that do not fit stay
    /// home (a card's own ask brings them later).
    #[test]
    fn handed_manifests_ride_inside_the_page_budget() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let bob = keys(2).1;
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let mut items = Vec::new();
        for n in 1..=3u8 {
            let (mid, cid) = (format!("m-{n}"), format!("{n}").repeat(64));
            let fid = real_card(&store, &bob, &mid, &[n; 40]);
            cs.save_manifest("srv", "srv-general", &handed(&cid, &bob, &mid)).unwrap();
            store.set_file_content_id(&mid, &cid).unwrap();
            let card = store.get_file_metadata(&fid).unwrap().unwrap();
            items.push(serde_json::from_value::<SyncMessageItem>(serde_json::json!({
                "s": bob, "t": "", "ts": 1, "mid": mid, "file_id": fid,
                "file_meta": serde_json::to_value(SyncFileMetaItem::from_stored(&card, bob.clone())).unwrap(),
            })).unwrap());
        }
        let one = super::super::sync_handler::json_len(&manifest_to_hand(&store, &cs, "srv", "srv-general", &store.get_file_metadata(&items[0].file_meta.as_ref().unwrap().fid).unwrap().unwrap()).unwrap()) + 6;
        let before = super::super::sync_handler::json_len(&items);
        attach_handed_manifests(&store, &db, &pass, "srv", "srv-general", &mut items, 2 * one + 1, false);
        assert_eq!(items.iter().filter(|i| i.file_meta.as_ref().unwrap().vm.is_some()).count(), 2, "manifests past the page's room rode");
        assert!(super::super::sync_handler::json_len(&items) - before <= 2 * one + 1, "the page grew past its room");
        let sync = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/sync_handler.rs")).unwrap();
        let room = sync.find("let room = SYNC_PAGE_WIRE_BYTES.saturating_sub(json_len(&envelope));").expect("the page's room is what its budget leaves");
        assert!(room < sync.find("attach_handed_manifests(&store, &path, &pass, &sid, &cid, messages, room, asker_is_ours);").expect("handed inside it"));
    }

    /// A handed manifest is kept as ours only with what a rebuild proves: erasure shard
    /// hashes stay only when an encode of the rebuilt content gives the same ones.
    #[test]
    fn a_proven_handed_manifest_keeps_only_pins_its_encode_gives() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![3u8; 900];
        let fid = real_card(&store, &bob, "m-bob", &bytes);
        let (whole, packed) = sealed(&bytes, &bob, "m-bob");
        let cid = whole.content_id.clone();
        let shards = crate::vault::erasure::encode(packed[0].as_ref().unwrap(), 3, 2, &cid).unwrap();
        let honest: Vec<String> = shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
        let packed: Vec<Option<Vec<u8>>> = shards.into_iter().map(Some).collect();
        let erasure = |hashes: Vec<String>| crate::vault::pipeline::VaultManifest { k: 3, m: 2, shard_count: 5, shard_hashes: hashes, ..whole.clone() };

        hand(&store, &states, &local, &fid, &erasure(honest.clone()), &db, &pass);
        let (by, heard) = pull_by(&cs, &fid, &cid);
        assert!(by.shard_hashes.is_empty(), "a handed manifest pinned shards");
        rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass).ok().unwrap();
        assert_eq!(cs.load_manifest(&cid).unwrap().unwrap().shard_hashes, honest, "honest pins were lost");

        cs.delete_manifest(&cid).unwrap();
        store.link_file_content(&fid, "").unwrap();
        cs.hear_manifest(&fid, "hander", &bob, "srv", "srv-general", &erasure(vec!["a".repeat(64); 5]), 0).unwrap();
        let (by, heard) = pull_by(&cs, &fid, &cid);
        rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass).ok().unwrap();
        assert!(cs.load_manifest(&cid).unwrap().unwrap().shard_hashes.is_empty(), "a sender's pins were kept");
    }

    /// A candidate may sit beside another creator's manifest (the first one heard may be
    /// the lie); the creator's own manifest of its post drops only its own cards'
    /// candidates; and a sync answer hands over only manifests from their creators.
    #[test]
    fn a_handed_manifest_only_fills_and_is_never_handed_on() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (bob, carol) = (keys(2).1, keys(3).1);
        let (states, local) = server_with(&[&bob, &carol], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let (cid, own) = ("c".repeat(64), "e".repeat(64));
        card_in(&store, &"f".repeat(64), "m-bob", &bob, false, None);
        card_in(&store, &"1".repeat(64), "m-carol", &carol, false, None);
        let first = handed(&cid, &bob, "m-bob");
        assert!(cs.hear_manifest(&"f".repeat(64), "hander", &bob, "srv", "srv-general", &first, 0).unwrap());
        cs.save_manifest("srv", "srv-general", &handed(&own, &bob, "m-own")).unwrap();
        assert!(cs.hear_manifest(&"1".repeat(64), "hander", &carol, "srv", "srv-general", &handed(&own, &carol, "m-carol"), 0).unwrap(), "a candidate beside another creator's manifest was refused");

        // Bob's own manifest links his card and drops his card's candidates, never Carol's.
        let json = serde_json::to_string(&first).unwrap();
        ingest_vault_manifest(&states, &local, &bob, "srv", "srv-general", &json, &db, &pass);
        assert_eq!(cs.heard_content_of_card(&"f".repeat(64)).unwrap(), None, "the creator's manifest left its card's candidate");
        assert!(cs.heard_content_of_card(&"1".repeat(64)).unwrap().is_some(), "Bob's manifest dropped Carol's card's candidate");
        assert_eq!(download_manifest(&cs, &cid).unwrap().unwrap().1, None);

        // Only a creator's own manifest is handed on, and only with its own post's card.
        card_in(&store, &"9".repeat(64), "m-5", &bob, false, None);
        cs.hear_manifest(&"9".repeat(64), "hander", &bob, "srv", "srv-general", &handed(&"5".repeat(64), &bob, "m-5"), 0).unwrap();
        store.set_file_content_id("m-5", &"5".repeat(64)).unwrap();
        let card = |fid: &str| store.get_file_metadata(fid).unwrap().unwrap();
        assert!(manifest_to_hand(&store, &cs, "srv", "srv-general", &card(&"f".repeat(64))).is_some());
        assert_eq!(manifest_to_hand(&store, &cs, "srv", "srv-general", &card(&"9".repeat(64))), None, "a handed manifest was handed on");
        assert_eq!(manifest_to_hand(&store, &cs, "srv", "srv-other", &card(&"f".repeat(64))), None, "handed in another channel's answer");
        card_in(&store, &"8".repeat(64), "m-other", &bob, false, None);
        store.set_file_content_id("m-other", &cid).unwrap();
        assert_eq!(manifest_to_hand(&store, &cs, "srv", "srv-general", &card(&"8".repeat(64))), None, "handed with another post's card");

        // Never a manifest whose creator is not the card's author, nor one over the cap.
        let mallory = keys(4).1;
        let (theirs, big) = ("7".repeat(64), "6".repeat(64));
        cs.save_manifest("srv", "srv-general", &handed(&theirs, &mallory, "m-7")).unwrap();
        card_in(&store, &"7".repeat(64), "m-7", &bob, false, None);
        store.set_file_content_id("m-7", &theirs).unwrap();
        assert_eq!(manifest_to_hand(&store, &cs, "srv", "srv-general", &card(&"7".repeat(64))), None, "handed another creator's manifest");
        let oversized = crate::vault::pipeline::VaultManifest { file_name: "n".repeat(HANDED_MANIFEST_MAX), ..handed(&big, &bob, "m-6") };
        cs.save_manifest("srv", "srv-general", &oversized).unwrap();
        card_in(&store, &"6".repeat(64), "m-6", &bob, false, None);
        store.set_file_content_id("m-6", &big).unwrap();
        assert_eq!(manifest_to_hand(&store, &cs, "srv", "srv-general", &card(&"6".repeat(64))), None, "handed a manifest over the cap");
    }

    /// N4: a card keeps one candidate per member that handed it one, a few at most; the
    /// author's always finds room; the author's is tried first.
    #[test]
    fn a_card_keeps_a_few_candidates_one_per_member() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let kept = |source: &str, n: char, at: i64| {
            cs.hear_manifest(&fid, source, &bob, "srv", "srv-general", &handed(&n.to_string().repeat(64), &bob, "m-bob"), at).unwrap()
        };
        for (i, source) in ["m1", "m2", "m3", "m4"].iter().enumerate() {
            assert!(kept(source, 'a', i as i64));
        }
        assert!(!kept("m5", 'b', 9), "a fifth member's candidate pushed one out");
        assert!(kept("m2", 'c', 10), "a member's newer handover was refused");
        assert_eq!(cs.card_candidates(&fid).unwrap().len(), crate::vault::content_store::MAX_CARD_CANDIDATES as usize);
        assert_eq!(cs.card_candidate(&fid, &bob).unwrap().unwrap().source, "m1", "the first heard is not tried first");
        assert!(kept(&bob, 'd', 11), "the author's own found no room");
        assert_eq!(cs.card_candidates(&fid).unwrap().len(), crate::vault::content_store::MAX_CARD_CANDIDATES as usize);
        assert_eq!(cs.card_candidate(&fid, &bob).unwrap().unwrap().source, bob, "the author's is not tried first");
        cs.forget_candidate(&fid, &bob).unwrap();
        assert_eq!(cs.card_candidate(&fid, &bob).unwrap().unwrap().source, "m1", "a disproven candidate is tried again");
    }

    /// N3: each press asks the next member for a card's missing manifest (author first,
    /// then by standing), never two within a double tap, and goes round again once all
    /// were asked; a person's new press asks every holder passed over again.
    #[test]
    fn a_card_press_walks_on_to_the_next_member() {
        let _g = super::super::resolver::test_lock();
        let (bob, carol, dave) = (keys(2).1, keys(3).1, keys(4).1);
        let (states, _) = server_with(&[&bob, &carol, &dave], 0);
        let state = states.get("srv").unwrap();
        let order = card_ask_order(state, &carol, [dave.clone(), bob.clone(), carol.clone()]);
        assert_eq!(order[0], carol, "the author is not asked first");
        assert_eq!(order.len(), 3);
        let mut asks = ShardAsks::default();
        let press = |asks: &mut ShardAsks, fid: &str| {
            if let Some(ask) = asks.card_asks.get_mut(fid) {
                ask.at -= CARD_ASK_GAP;
            }
            next_card_asker(asks, fid, &order)
        };
        let asked: Vec<String> = (0..3).map(|_| press(&mut asks, "f1").unwrap()).collect();
        assert_eq!(asked, order, "a press asked a member again before every other one");
        assert_eq!(next_card_asker(&mut asks, "f1", &order), None, "a double tap asked a second member");
        assert_eq!(press(&mut asks, "f1").as_ref(), Some(&order[0]), "the walk never went round again");
        assert_eq!(next_card_asker(&mut asks, "f2", &order).as_ref(), Some(&order[0]), "another card's walk is shared");
        assert!(next_card_asker(&mut asks, "f3", &[]).is_none());

        let cid = "c".repeat(64);
        holder_lacks_shard(&mut asks, &cid, "bob-dev");
        assert!(take_repull(&mut asks, &cid));
        person_asked_again(&mut asks, &cid);
        assert!(!holder_refuted(&asks, &cid, "bob-dev"), "a press left a passed holder out");
        assert_eq!(asks.pulls[&cid].repulls, 0);
        let ops = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/vault_ops.rs")).unwrap();
        assert!(ops.contains("    if user_asked {\n        person_asked_again(vault_shard_asks, &content_id);"), "a press no longer asks everyone again");
    }

    /// F7: the 500 ms sweep only asks again; it never loads shard bytes or rebuilds on
    /// the event loop.
    #[test]
    fn the_vault_sweep_only_asks_again() {
        let read = |file: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        let swarm = read("src/node/swarm.rs");
        let arm = &swarm[swarm.find("_ = stream_progress_timer.tick() => {").expect("the sweep")..];
        let arm = &arm[..arm.find("// Snapshot progress under lock").expect("its vault part")];
        assert!(arm.contains("vault_ops::walk_on_pending_download("), "the sweep no longer walks on");
        assert!(arm.contains("vault_ops::settle_streams("), "the sweep counts landed streams as on their way");
        assert!(!arm.contains("handle_vault_download_file(") && !arm.contains("local_shards("), "the sweep rebuilds on the event loop");
        let ops = read("src/node/vault_ops.rs");
        let walk = &ops[ops.find("fn shards_still_missing(").unwrap()..];
        let walk = &walk[..walk.find("\n}").unwrap()];
        assert!(!walk.contains("gather_vault_shards(") && !walk.contains("rebuild") && !walk.contains("read_shard"), "the sweep's view reads shard bytes");
        let walk_on = &ops[ops.find("pub(crate) async fn walk_on_pending_download(").unwrap()..];
        let walk_on = &walk_on[..walk_on.find("\n}").unwrap()];
        assert!(walk_on.contains("shards_still_missing(") && !walk_on.contains("local_shards("), "the sweep's walk rebuilds");
    }

    /// Item (a), N6: a card asks for its post only on a person's press, only while it is a
    /// file of an open channel we read in a server that vaults, never a voice note, and
    /// only while we hold its manifest neither from its creator nor as a candidate.
    #[test]
    fn only_a_card_without_its_manifest_asks_for_it() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (bob, carol) = (keys(2).1, keys(3).1);
        let (mut states, local) = server_with(&[&bob, &carol], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        card_in(&store, &"a".repeat(64), "m-pic", &bob, true, None);
        card_in(&store, "legacy-id", "m-old", &bob, false, None);
        store.insert_file_metadata(
            &"9".repeat(64), "voice_1730000000000_12345.ogg", "ogg", "audio/ogg", 40, 0, false, None, None, Some("m-voice"),
            "channel", "srv:srv-general", &bob, false, 1, None, None, None,
        ).unwrap();
        let card = |fid: &str| store.get_file_metadata(fid).unwrap().unwrap();
        let lacks = |states: &HashMap<String, ServerState>, fid: &str| card_lacks_manifest(&store, &cs, states.get("srv").unwrap(), &local, &card(fid));
        assert_eq!(lacks(&states, &fid), Some(("srv".into(), "srv-general".into(), "m-bob".into())));
        assert!(lacks(&states, &"a".repeat(64)).is_some(), "a vaulted picture never asks (Save from the vault)");
        assert_eq!(lacks(&states, &"9".repeat(64)), None, "a voice note asked for a manifest");
        assert_eq!(lacks(&states, "legacy-id"), None, "a card committing to nothing asked");
        let (small, _) = server_with(&[&bob], 0);
        assert_eq!(lacks(&small, &fid), None, "a server too small for the vault asked");
        cs.hear_manifest(&fid, "hander", &bob, "srv", "srv-general", &handed(&"c".repeat(64), &bob, "m-bob"), 0).unwrap();
        assert_eq!(lacks(&states, &fid), None, "a card with a handed manifest asked again");
        cs.forget_heard_card(&fid).unwrap();
        cs.save_manifest("srv", "srv-general", &handed(&"c".repeat(64), &bob, "m-bob")).unwrap();
        store.set_file_content_id("m-bob", &"c".repeat(64)).unwrap();
        assert_eq!(lacks(&states, &fid), None, "a card with its creator's manifest asked");
        cs.delete_manifest(&"c".repeat(64)).unwrap();
        states.get_mut("srv").unwrap().channels.get_mut("srv-general").unwrap().visibility =
            crate::crdt::server_state::ChannelVisibility::AdminPlus;
        assert_eq!(lacks(&states, &fid), None, "a restricted channel's card asked");

        // Only a press asks: the FileRequest arm (auto-pulls too) never does, and the one
        // FFI Dart calls on a press tells the node of it only for a card naming no content.
        let read = |file: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap().replace("\r\n", "\n");
        let swarm = read("src/node/swarm.rs");
        let arm = &swarm[swarm.find("NodeCommand::RequestFile { file_id, peer_id: peer_id_str, chunks } => {").expect("the arm")..];
        let arm = &arm[..arm.find("NodeCommand::CancelFileRequest").expect("its end")];
        assert!(!arm.contains("ask_card_manifests(") && !arm.contains("handle_card_pressed("), "an auto-pull asks for manifests");
        // The press itself, and a parked press whose card an ask's answer handed a manifest.
        assert_eq!(swarm.matches("vault_ops::handle_card_pressed(").count(), 2);
        let api = read("src/api/storage.rs");
        let ffi = &api[api.find("pub fn press_vault_card(").unwrap()..];
        let ffi = &ffi[..ffi.find("\n}").unwrap()];
        assert!(ffi.contains("NodeCommand::VaultCardPressed { file_id, reply: Some(reply) }"), "the press never reaches the node");
        assert!(!ffi.contains("heard") && !ffi.contains("candidate"), "a handed manifest names content to Dart");
        let lib = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/src");
        let mut callers = Vec::new();
        let mut dirs = vec![lib];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() && !path.ends_with("rust") {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "dart")
                    && std::fs::read_to_string(&path).unwrap_or_default().contains("pressVaultCard(")
                {
                    callers.push(path.file_name().unwrap().to_string_lossy().to_string());
                }
            }
        }
        assert_eq!(callers, vec!["file_attachment_widget.dart".to_string()], "pressVaultCard is called outside the Download press");
    }

    /// One holder per shard at a time, and a holder that stays silent, lacks the shard or
    /// never lands its stream is passed over at the next sweep, never waited out.
    #[test]
    fn a_silent_or_empty_vault_holder_is_passed_over() {
        let _g = super::super::resolver::test_lock();
        let mut asks = ShardAsks::default();
        let (cid, quiet_cid) = ("c".repeat(64), "q".repeat(64));
        let pending = HashMap::from([(cid.clone(), ("srv".to_string(), 1usize, 1usize))]);
        stamp_shard_ask(&mut asks, &cid, 0, "bob-dev", "us", None);
        stamp_shard_ask(&mut asks, &quiet_cid, 0, "carol-dev", "us", None);
        assert!(ask_in_flight(&asks, &cid, 0), "a fresh ask is not in flight");
        assert!(quiet_pulls(&mut asks, &pending).is_empty(), "a fresh ask was passed over");

        let long_ago = std::time::Instant::now() - SHARD_SILENT_AFTER - std::time::Duration::from_millis(10);
        for ask in asks.asks.values_mut() {
            ask.at = long_ago;
        }
        assert!(!ask_in_flight(&asks, &cid, 0));
        assert_eq!(quiet_pulls(&mut asks, &pending), vec![("srv".to_string(), cid.clone())]);
        assert!(holder_refuted(&asks, &cid, "bob-dev"), "the silent holder is asked again");
        assert!(!asks.asks.contains_key(&format!("{cid}:0")), "the silent ask stays open beside the next");
        assert!(asks.asks.contains_key(&format!("{quiet_cid}:0")), "an ask no download waits on was dropped");
        assert!(!take_shard_ask(&mut asks, &cid, 0, "bob-dev"), "the silent holder's late answer was taken");

        // F2: a shard whose holder answered and streams its bytes stays in flight, and its
        // holder is never passed over meanwhile; N2: a stream that never lands is silence.
        stamp_shard_ask(&mut asks, &cid, 1, "erin-dev", "us", None);
        assert!(take_shard_ask(&mut asks, &cid, 1, "erin-dev"));
        note_shard_streaming(&mut asks, &cid, 1, "erin-dev", "us");
        assert!(ask_in_flight(&asks, &cid, 1), "a shard on its way was asked again");
        assert!(quiet_pulls(&mut asks, &pending).is_empty());
        assert!(!holder_refuted(&asks, &cid, "erin-dev"), "a streaming holder was passed over");
        asks.streaming.get_mut(&format!("{cid}:1")).unwrap().at = std::time::Instant::now() - SHARD_STREAM_WAIT;
        assert!(!ask_in_flight(&asks, &cid, 1), "a stream that died held its shard for good");
        assert_eq!(quiet_pulls(&mut asks, &pending), vec![("srv".to_string(), cid.clone())], "a stream that never landed is waited on");
        assert!(holder_refuted(&asks, &cid, "erin-dev"), "a holder whose stream never landed is asked first again");
        assert!(asks.streaming.is_empty());

        holder_lacks_shard(&mut asks, &cid, "dave-dev");
        assert!(holder_refuted(&asks, &cid, "dave-dev"));
        assert_eq!(quiet_pulls(&mut asks, &pending), vec![("srv".to_string(), cid.clone())], "an empty holder waited for the silence");
        assert!(quiet_pulls(&mut asks, &pending).is_empty());
    }

    /// N2: a stream that landed (stored, refused or dropped, on either lane: each removes
    /// its registration first) no longer holds its shard; one still awaited does.
    #[test]
    fn a_settled_stream_frees_its_shard() {
        let _g = super::super::resolver::test_lock();
        let mut asks = ShardAsks::default();
        let cid = "c".repeat(64);
        let pending = |sender: &str| PendingShardStream {
            server_id: "srv".into(), content_id: cid.clone(), shard_index: 0, shard_key: String::new(), k: 0, m: 0,
            total_size: 0, tier: "standard".into(), sender: sender.into(), stream_id: String::new(), pledge: 0, asked: true,
            recovery: false,
        };
        note_shard_streaming(&mut asks, &cid, 0, "eve-dev", "us");
        settle_streams(&mut asks, &HashMap::from([(format!("{cid}:0"), pending("eve-dev"))]));
        assert!(ask_in_flight(&asks, &cid, 0), "a stream still awaited was settled");
        settle_streams(&mut asks, &HashMap::from([(format!("{cid}:0"), pending("frank-dev"))]));
        assert!(!ask_in_flight(&asks, &cid, 0), "another holder's registration kept a settled stream on its way");
        note_shard_streaming(&mut asks, &cid, 0, "eve-dev", "us");
        settle_streams(&mut asks, &HashMap::new());
        assert!(!ask_in_flight(&asks, &cid, 0), "a landed stream still counts as on its way");
        let swarm = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs")).unwrap();
        for lane in ["file_handler::handle_webrtc_transfer_complete(", "file_handler::handle_completed_stream(\n"] {
            let at = swarm.find(&format!("let repull = {lane}")).unwrap_or_else(|| panic!("{lane} no longer returns its repull"));
            let after = &swarm[at..at + 1600];
            let settle = after.find("vault_ops::settle_streams(").expect("a lane never settles its streams");
            assert!(settle < after.find("handle_vault_repull(").expect("its repull"), "{lane}: the repull runs before the stream is settled");
        }
    }

    /// N7: a failed rebuild by a candidate (which pins nothing) deletes only the copies
    /// this download pulled, never one held before it; with none pulled, the candidate is
    /// to blame and goes.
    #[test]
    fn a_failed_rebuild_by_a_handed_manifest_deletes_only_what_it_pulled() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let vault = tmp.path().join("vault");
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![7u8; 900];
        let fid = real_card(&store, &bob, "m-bob", &bytes);
        let (whole, packed) = sealed(&bytes, &bob, "m-bob");
        let cid = whole.content_id.clone();
        let shards = crate::vault::erasure::encode(packed[0].as_ref().unwrap(), 3, 2, &cid).unwrap();
        for si in 0..3u16 {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        // A geometry lie: the right content, the wrong split.
        let lie = crate::vault::pipeline::VaultManifest { k: 2, m: 3, shard_count: 5, ..whole.clone() };
        hand(&store, &states, &local, &fid, &lie, &db, &pass);
        note_heard_pull(&cid, &fid, "hander");
        let held = |si: u16| cs.has_shard(&crate::vault::content_store::shard_key(&cid, si)).unwrap();
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert!(planned.is_err(), "a geometry lie rebuilt a file");
        assert!(held(0) && held(1) && held(2), "a failed rebuild by a handed manifest deleted copies held before it");
        assert_eq!(cs.heard_content_of_card(&fid).unwrap(), None, "a candidate with nothing pulled to blame stayed");

        // A copy that names its own split is not the geometry lie's to blame, even one we pulled.
        hand(&store, &states, &local, &fid, &lie, &db, &pass);
        note_heard_pull(&cid, &fid, "hander");
        let _ = local_shards(&states, &vault, "srv", &cid, &local, &std::collections::HashSet::from([1u16]), &db, &pass);
        assert!(held(0) && held(1) && held(2), "a geometry lie deleted a copy of the real split");
        // The true split, with a bad copy this download pulled: only that one goes.
        let key1 = crate::vault::content_store::shard_key(&cid, 1);
        cs.delete_shard("srv", &key1).unwrap();
        cs.store_shard("srv", &cid, 1, 3, 2, 0, StorageTier::Standard, b"a bad copy we pulled").unwrap();
        let split = crate::vault::pipeline::VaultManifest { k: 3, m: 2, shard_count: 5, ..whole.clone() };
        hand(&store, &states, &local, &fid, &split, &db, &pass);
        note_heard_pull(&cid, &fid, "hander");
        let _ = local_shards(&states, &vault, "srv", &cid, &local, &std::collections::HashSet::from([1u16]), &db, &pass);
        assert!(held(0) && !held(1) && held(2), "only the copy this download pulled may go");
        assert!(cs.heard_content_of_card(&fid).unwrap().is_some(), "a candidate was blamed for a copy it pulled");
    }

    /// The vault cache is keyed by content alone: a cached file stands only for the cards
    /// that commit to it. A linked card that refuses it is unlinked (never a veto), that
    /// try completes nothing, and the next one stands; a candidate's card is judged too.
    #[test]
    fn a_cached_file_stands_only_for_cards_that_commit_to_it() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&db, &pass).expect("init ring");
        let vault = tmp.path().join("vault");
        let (carol, mallory, bob) = (keys(3).1, keys(4).1, keys(2).1);
        let (states, local) = server_with(&[&carol, &mallory, &bob], 0);
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![4u8; 40];
        let carol_fid = real_card(&store, &carol, "m-carol", &bytes);
        let mal_fid = real_card(&store, &mallory, "m-mal", &[9u8; 40]);
        let (carols, _) = sealed(&bytes, &carol, "m-carol");
        let cid = carols.content_id.clone();
        cs.save_manifest("srv", "srv-general", &carols).unwrap();
        store.set_file_content_id("m-carol", &cid).unwrap();
        store.link_file_content(&mal_fid, &cid).unwrap();
        // Cached by an earlier download as the manifest named it, and as a card names it.
        for ext in ["bin", "pdf"] {
            crate::vault::pipeline::write_to_cache(&cid, ext, &bytes).unwrap();
        }
        let first = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert_eq!(first.as_ref().err().map(String::as_str), Some(VAULT_RECHECK), "a cached file stood for a card refusing it");
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap(), None, "the refusing card stays linked");
        assert_eq!(store.get_content_id_for_file(&carol_fid).unwrap().as_deref(), Some(cid.as_str()), "a card that commits to the file was unlinked");
        assert!(matches!(local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass), Ok(LocalShards::Done(_))), "the refusing card vetoed the file");

        // A candidate's card is judged against the cache: Bob's refuses Carol's bytes.
        let bob_fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let claim = crate::vault::pipeline::VaultManifest { creator_peer_id: bob.clone(), message_id: "m-bob".into(), ..carols.clone() };
        hand(&store, &states, &local, &bob_fid, &claim, &db, &pass);
        note_heard_pull(&cid, &bob_fid, "hander");
        assert!(local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass).is_err(), "a cached file stood for a candidate's card refusing it");
        assert_eq!(store.get_content_id_for_file(&bob_fid).unwrap(), None);
        assert_eq!(cs.heard_content_of_card(&bob_fid).unwrap(), None, "a candidate its card refused stays");
        let api = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/crdt.rs")).unwrap();
        assert!(api.contains("if cache_stands(&content_id, &cached_path) {"), "the FFI's cache hit stands unjudged");
        for ext in ["bin", "pdf"] {
            let _ = crate::node::at_rest::remove(&crate::vault::pipeline::cache_path(&cid, ext));
        }
        crate::node::at_rest::reset_for_test();
    }

    /// N5: a linked card that refuses the rebuilt file is unlinked, never a veto: that
    /// download completes nothing (the person may have asked for that card), the next one
    /// stands; when no linked card accepts it, the file is refused.
    #[test]
    fn a_rebuild_unlinks_a_card_that_refuses_it_and_completes_nothing() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (carol, mallory) = (keys(3).1, keys(4).1);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![4u8; 40];
        let carol_fid = real_card(&store, &carol, "m-carol", &bytes);
        let mal_fid = real_card(&store, &mallory, "m-mal", &[9u8; 40]);
        let (carols, packed) = sealed(&bytes, &carol, "m-carol");
        let cid = carols.content_id.clone();
        store.link_file_content(&mal_fid, &cid).unwrap();
        assert!(
            matches!(rebuild_checked(&cs, &cid, &carols, None, &packed, &db, &pass), Err(RebuildFailed::File(e)) if e == super::super::file_handler::FORGED_FILE_ERROR),
            "a file no linked card commits to was taken",
        );
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap(), None, "a card refusing the file stays linked");
        store.link_file_content(&mal_fid, &cid).unwrap();
        store.link_file_content(&carol_fid, &cid).unwrap();
        assert!(
            matches!(rebuild_checked(&cs, &cid, &carols, None, &packed, &db, &pass), Err(RebuildFailed::File(e)) if e == VAULT_RECHECK),
            "a download that unlinked a card completed",
        );
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap(), None);
        assert_eq!(rebuild_checked(&cs, &cid, &carols, None, &packed, &db, &pass).ok(), Some(bytes.clone()), "a card refusing the file vetoed it");
        // The FFI's cache shortcut stands only while every linked card commits to the file.
        assert!(crate::api::crdt::cached_vault_file_stands(&store, &cid, &bytes));
        store.link_file_content(&mal_fid, &cid).unwrap();
        assert!(!crate::api::crdt::cached_vault_file_stands(&store, &cid, &bytes), "the FFI served a cached file a linked card refuses");
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap().as_deref(), Some(cid.as_str()), "the FFI's check unlinked a card");
    }

    /// A press on a video poster whose video has no manifest of ours downloads by the
    /// candidate a poster of it holds.
    #[test]
    fn a_poster_press_downloads_by_its_candidate() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let bob = keys(2).1;
        let (states, local) = server_with(&[&bob], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let cid = "d".repeat(64);
        let video = crate::node::VideoThumbRef { cid: cid.clone(), ext: "mp4".into(), name: "clip.mp4".into(), size: 40, dur_ms: 1 };
        card_in(&store, &"b".repeat(64), "m-vid", &bob, true, Some(&video));
        hand(&store, &states, &local, &"b".repeat(64), &handed(&cid, &bob, "m-vid"), &db, &pass);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut channel_asks = super::super::channel_asks::ChannelAsks::default();
        poster_pressed(&mut ShardAsks::default(), &mut channel_asks, &tx, &HashMap::new(), &states, &local, &cid, &db, &pass);
        assert_eq!(heard_pull(&cid), Some(HeardPull { fid: "b".repeat(64), source: "hander".into() }), "a poster's press ignored its candidate");
        assert!(download_manifest(&cs, &cid).unwrap().unwrap().1.is_some());
        end_heard_pull(&cid);
    }

    /// N5: while a card's candidate is pulled, its shards are judged by that candidate,
    /// never by the pins of a manifest another creator sent first for the content: a
    /// squatter's wrong pins would refuse every real shard and refute every honest holder.
    #[test]
    fn a_candidates_pull_judges_shards_by_the_candidate() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let bob = keys(2).1;
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let shards: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 8]).collect();
        let cid = "e3".repeat(32);
        cs.save_manifest("srv", "srv-general", &manifest_for(&cid, 3, 2, vec!["a".repeat(64); 5])).unwrap();
        assert!(shard_bytes_refused(&cs, &cid, 1, &shards[1], false).is_some(), "SETUP the squatter's pins refuse the real shard");
        let candidate = crate::vault::pipeline::VaultManifest { k: 3, m: 2, shard_count: 5, ..handed(&cid, &bob, "m-bob") };
        cs.hear_manifest(&fid, "hander", &bob, "srv", "srv-general", &candidate, 0).unwrap();
        note_heard_pull(&cid, &fid, "hander");
        assert_eq!(shard_bytes_refused(&cs, &cid, 1, &shards[1], false), None, "a squatter's pins refused the shard a candidate's pull asked for");
        assert!(shard_bytes_refused(&cs, &cid, 1, &shards[1], true).is_some(), "an unasked copy landed while a candidate is pulled");
        end_heard_pull(&cid);
    }

    // ── rr2 (second hostile review of x2-vault): each asserts the SAFE behaviour ──

    /// rr2 F-A, N1: a handed content id no member holds a shard of never moves the card's
    /// Download off its FileRequest path (only a proven link names content to Dart), and
    /// a pull that finds no member holding any shard of it drops it, so the card asks again.
    #[test]
    fn rr2_a_handed_content_nobody_holds_never_strands_the_card() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (bob, mallory) = (keys(2).1, keys(3).1);
        let (states, local) = server_with(&[&bob, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let card = store.get_file_metadata(&fid).unwrap().unwrap();
        assert!(card_lacks_manifest(&store, &cs, states.get("srv").unwrap(), &local, &card).is_some(), "SETUP");
        let nowhere = handed(&"e".repeat(64), &bob, "m-bob");
        hand_from(&store, &states, &local, &fid, &nowhere, &mallory, &db, &pass);
        assert_eq!(store.get_content_id_for_file(&fid).unwrap(), None, "a handed content id moved the card's Download onto the vault");
        note_heard_pull(&nowhere.content_id, &fid, &mallory);
        let pull = shards_still_missing(&states, &tmp.path().join("vault"), "srv", &nowhere.content_id, &db, &pass).unwrap();
        assert_eq!((pull.have, pull.need), (0, 1), "SETUP: nothing to rebuild from, so no rebuild ever judges the row");
        let mut asks = ShardAsks::default();
        assert!(!drop_unheld_candidate(&asks, &nowhere.content_id, 0, &db, &pass), "a pull that asked nobody dropped a candidate");
        holder_lacks_shard(&mut asks, &nowhere.content_id, "carol-dev");
        assert!(!drop_unheld_candidate(&asks, &nowhere.content_id, 1, &db, &pass), "a candidate whose content we hold part of was dropped");
        assert!(drop_unheld_candidate(&asks, &nowhere.content_id, 0, &db, &pass));
        let ops = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/vault_ops.rs")).unwrap().replace("\r\n", "\n");
        let production = ops.split("#[cfg(test)]\nmod tests").next().unwrap();
        let ask = &production[production.find("async fn ask_holders(").expect("ask_holders")..];
        let ask = &ask[..ask.find("\n}\n").unwrap()];
        assert!(ask.contains("drop_unheld_candidate(vault_shard_asks, &content_id, online_holders, db_path, db_passphrase);"), "a pull that found nobody keeps its candidate");
        let stranded = cs.heard_content_of_card(&fid).unwrap().is_some()
            && card_lacks_manifest(&store, &cs, states.get("srv").unwrap(), &local, &card).is_none();
        assert!(!stranded, "a handed content id nobody holds keeps Bob's card on a vault download that can never finish, and the card never asks again");
        assert_eq!(heard_pull(&nowhere.content_id), None);
    }

    /// rr2 F-B, N4: one claim on ANOTHER card (any card of the channel, on any row of any
    /// page Mallory serves) never drops the honest handover of Carol's card.
    #[test]
    fn rr2_a_claim_on_another_card_never_drops_an_honest_handover() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (bob, carol, mallory) = (keys(2).1, keys(3).1, keys(4).1);
        let (states, local) = server_with(&[&bob, &carol, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bob_fid = real_card(&store, &bob, "m-bob", &[2u8; 40]);
        let carol_fid = real_card(&store, &carol, "m-carol", &[4u8; 40]);
        let (carols, _) = sealed(&[4u8; 40], &carol, "m-carol");
        hand(&store, &states, &local, &carol_fid, &carols, &db, &pass);
        assert!(cs.heard_content_of_card(&carol_fid).unwrap().is_some(), "SETUP");
        let claim = crate::vault::pipeline::VaultManifest { creator_peer_id: bob.clone(), message_id: "m-bob".into(), ..carols.clone() };
        hand_from(&store, &states, &local, &bob_fid, &claim, &mallory, &db, &pass);
        // Mallory's newer, wrong handover for Carol's card sits beside the honest one.
        let wrong = crate::vault::pipeline::VaultManifest { encryption_key: "11".repeat(32), ..carols.clone() };
        hand_from(&store, &states, &local, &carol_fid, &wrong, &mallory, &db, &pass);
        assert_eq!(
            cs.heard_content_of_card(&carol_fid).unwrap().as_deref(),
            Some(carols.content_id.as_str()),
            "one unproven claim on Bob's card dropped Carol's honest handover",
        );
        assert_eq!(cs.card_candidates(&carol_fid).unwrap().len(), 2, "a newer handover from another member replaced the honest one");
    }

    /// rr2 F-C, N5 (released since 0.12.0): a member who read Carol's manifest stores a
    /// live one of its own for the same content first; Carol's own manifest is then kept
    /// as her card's candidate, her card's handover stays, and a rebuild her card accepts
    /// makes hers the content's manifest, in place of the squatter's.
    #[test]
    fn rr2_a_live_manifest_for_another_files_content_never_keeps_the_real_one_out() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (carol, mallory) = (keys(3).1, keys(4).1);
        let (states, local) = server_with(&[&carol, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let carol_bytes = vec![4u8; 40];
        let carol_fid = real_card(&store, &carol, "m-carol", &carol_bytes);
        let (carols, packed) = sealed(&carol_bytes, &carol, "m-carol");
        let cid = carols.content_id.clone();
        hand(&store, &states, &local, &carol_fid, &carols, &db, &pass);
        let squat = crate::vault::pipeline::VaultManifest { creator_peer_id: mallory.clone(), message_id: "m-mal".into(), ..carols.clone() };
        ingest_vault_manifest(&states, &local, &mallory, "srv", "srv-general", &serde_json::to_string(&squat).unwrap(), &db, &pass);
        ingest_vault_manifest(&states, &local, &carol, "srv", "srv-general", &serde_json::to_string(&carols).unwrap(), &db, &pass);
        hand(&store, &states, &local, &carol_fid, &carols, &db, &pass);
        let named = store.get_content_id_for_file(&carol_fid).unwrap().or(cs.heard_content_of_card(&carol_fid).unwrap());
        assert_eq!(named.as_deref(), Some(cid.as_str()), "Mallory's live manifest for Carol's content keeps Carol's card from ever naming it");
        assert!(cs.card_candidates(&carol_fid).unwrap().iter().any(|c| c.source == carol), "Carol's own manifest was refused");
        let first = cs.card_candidate(&carol_fid, &carol).unwrap().unwrap();
        assert_eq!(first.source, carol, "the author's own candidate is not tried first");
        note_heard_pull(&cid, &carol_fid, &first.source);
        let (by, heard) = download_manifest(&cs, &cid).unwrap().unwrap();
        assert_eq!(rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass).ok(), Some(carol_bytes));
        assert_eq!(store.get_content_id_for_file(&carol_fid).unwrap().as_deref(), Some(cid.as_str()));
        assert_eq!(cs.load_manifest(&cid).unwrap().unwrap().creator_peer_id, carol, "the squatter's manifest still stands for Carol's content");
    }

    /// N5: a squatter whose own card the first-come manifest linked to someone else's
    /// content, with a wrong key, never vetoes the real file: the proven card's rebuild
    /// replaces the squatter's manifest and unlinks its card (that try completes nothing),
    /// and the next download stands.
    #[test]
    fn a_squatting_manifest_and_its_card_give_way_to_the_proven_card() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        let (carol, mallory) = (keys(3).1, keys(4).1);
        let (states, local) = server_with(&[&carol, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &tmp.path().join("vault")).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let carol_bytes = vec![4u8; 40];
        let carol_fid = real_card(&store, &carol, "m-carol", &carol_bytes);
        let mal_fid = real_card(&store, &mallory, "m-mal", &[9u8; 40]);
        let (carols, packed) = sealed(&carol_bytes, &carol, "m-carol");
        let cid = carols.content_id.clone();
        let squat = crate::vault::pipeline::VaultManifest {
            creator_peer_id: mallory.clone(), message_id: "m-mal".into(), encryption_key: "11".repeat(32), ..carols.clone()
        };
        ingest_vault_manifest(&states, &local, &mallory, "srv", "srv-general", &serde_json::to_string(&squat).unwrap(), &db, &pass);
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap().as_deref(), Some(cid.as_str()), "SETUP the first-come manifest links its own card");
        ingest_vault_manifest(&states, &local, &carol, "srv", "srv-general", &serde_json::to_string(&carols).unwrap(), &db, &pass);
        assert_eq!(cs.load_manifest(&cid).unwrap().unwrap().creator_peer_id, mallory, "a later creator's manifest replaced a held one unproven");
        assert_eq!(store.get_content_id_for_file(&carol_fid).unwrap(), None, "a later creator's manifest linked its card unproven");
        let (by, heard) = pull_by(&cs, &carol_fid, &cid);
        assert!(matches!(rebuild_checked(&cs, &cid, &by, heard.as_ref(), &packed, &db, &pass), Err(RebuildFailed::File(e)) if e == VAULT_RECHECK));
        assert_eq!(store.get_content_id_for_file(&carol_fid).unwrap().as_deref(), Some(cid.as_str()), "the proven card stays unlinked");
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap(), None, "the squatter's card still names Carol's content");
        assert_eq!(cs.load_manifest(&cid).unwrap().unwrap().encryption_key, carols.encryption_key, "the squatter's key still stands");
        assert_eq!(rebuild_checked(&cs, &cid, &cs.load_manifest(&cid).unwrap().unwrap(), None, &packed, &db, &pass).ok(), Some(carol_bytes));
        // The squatter sending again only adds a candidate its own card never proves.
        ingest_vault_manifest(&states, &local, &mallory, "srv", "srv-general", &serde_json::to_string(&squat).unwrap(), &db, &pass);
        assert_eq!(cs.load_manifest(&cid).unwrap().unwrap().creator_peer_id, carol, "a squatter's resend took the content back");
        assert_eq!(store.get_content_id_for_file(&mal_fid).unwrap(), None);
    }

    /// rr2 F-D, N2: once a stream's bytes landed and were refused (the holder refuted),
    /// the fresh pull no longer counts the shard as on its way.
    #[test]
    fn rr2_a_landed_stream_no_longer_counts_as_on_its_way() {
        let _g = super::super::resolver::test_lock();
        let mut asks = ShardAsks::default();
        let cid = "c".repeat(64);
        stamp_shard_ask(&mut asks, &cid, 0, "eve-dev", "us", None);
        assert!(take_shard_ask(&mut asks, &cid, 0, "eve-dev"));
        note_shard_streaming(&mut asks, &cid, 0, "eve-dev", "us");
        // The stream lands, its bytes are refused, and the download pulls afresh.
        refute_holder(&mut asks, &cid, "eve-dev");
        assert!(!ask_in_flight(&asks, &cid, 0), "a refused stream still counts as on its way: the fresh pull asks nobody for its shard");
    }

    // x2v round 4: pins only a rebuild proved delete held copies

    /// `author`'s file of post `mid` as the vault keeps it: the card, its manifest split
    /// 3+2 with its true pins, and every shard.
    pub(super) fn erasure_file(store: &crate::storage::MessageStore, author: &str, mid: &str, bytes: &[u8]) -> (crate::vault::pipeline::VaultManifest, Vec<Vec<u8>>) {
        real_card(store, author, mid, bytes);
        let (whole, packed) = sealed(bytes, author, mid);
        let cid = whole.content_id.clone();
        let shards = crate::vault::erasure::encode(packed[0].as_ref().unwrap(), 3, 2, &cid).unwrap();
        let pins = shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
        (crate::vault::pipeline::VaultManifest { k: 3, m: 2, shard_count: 5, shard_hashes: pins, ..whole }, shards)
    }

    /// A first-come manifest is its sender's word: wrong erasure pins, a wrong key or a
    /// wrong geometry made a download by it (a press on its sender's own card) delete held
    /// copies of the real content. They stay until a manifest a rebuild proves decides.
    #[test]
    fn a_squatters_pins_never_delete_held_copies() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&db, &pass).expect("init ring");
        let vault = tmp.path().join("vault");
        let (carol, mallory) = (keys(3).1, keys(4).1);
        let (states, local) = server_with(&[&carol, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes = vec![6u8; 900];
        let (carols, shards) = erasure_file(&store, &carol, "m-carol", &bytes);
        let cid = carols.content_id.clone();
        for si in 0..5u16 {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        let real = |si: u16| {
            cs.read_shard_unchecked("srv", &crate::vault::content_store::shard_key(&cid, si))
                .is_ok_and(|b| b == shards[si as usize])
        };
        // Mallory read Carol's manifest; hers names her own post (her card is the same file).
        let mal_fid = real_card(&store, &mallory, "m-mal", &bytes);
        store.link_file_content(&mal_fid, &cid).unwrap();
        let squat = crate::vault::pipeline::VaultManifest { creator_peer_id: mallory.clone(), message_id: "m-mal".into(), ..carols.clone() };
        let lies = [
            ("wrong pins", crate::vault::pipeline::VaultManifest { shard_hashes: vec!["a".repeat(64); 5], ..squat.clone() }),
            ("a wrong key", crate::vault::pipeline::VaultManifest { encryption_key: "11".repeat(32), shard_hashes: Vec::new(), ..squat.clone() }),
            ("a wrong geometry", crate::vault::pipeline::VaultManifest { k: 2, m: 3, shard_hashes: Vec::new(), ..squat.clone() }),
        ];
        for (lie, manifest) in lies {
            cs.save_manifest("srv", "srv-general", &manifest).unwrap();
            let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
            assert!(!matches!(planned, Ok(LocalShards::Done(_))), "{lie}: a squatter's manifest rebuilt a file");
            for si in 0..5u16 {
                assert!(real(si), "{lie}: a squatter's manifest deleted held copy {si} of the real content");
            }
        }
        // A manifest a rebuild proves decides, and keeps them all.
        cs.save_manifest("srv", "srv-general", &carols).unwrap();
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert!(matches!(planned, Ok(LocalShards::Done(_))), "the real manifest did not rebuild: {:?}", planned.as_ref().err());
        assert!((0..5u16).all(real), "a proven manifest deleted a real copy");
    }

    /// HOL-SEC-117 still holds under pins no rebuild proved yet: a copy planted before the
    /// manifest came never lands in the rebuild, the answers we ask for wait beside it,
    /// and once a rebuild proves the content the planted copy goes and the true shard
    /// takes its place. A copy of the content under another split stays.
    #[test]
    fn a_planted_shard_is_still_dropped_once_a_rebuild_proves_its_content() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&db, &pass).expect("init ring");
        let vault = tmp.path().join("vault");
        let (carol, mallory) = (keys(3).1, keys(4).1);
        let (states, local) = server_with(&[&carol, &mallory], 0);
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let held_is = |cid: &str, si: u16, want: &[u8]| {
            cs.read_shard_unchecked("srv", &crate::vault::content_store::shard_key(cid, si)).is_ok_and(|b| b == want)
        };

        // Planted at two of five indices: the other three rebuild it.
        let (carols, shards) = erasure_file(&store, &carol, "m-carol", &[6u8; 900]);
        let cid = carols.content_id.clone();
        cs.save_manifest("srv", "srv-general", &carols).unwrap();
        store.set_file_content_id("m-carol", &cid).unwrap();
        let forged = crate::vault::erasure::encode(&[9u8; 916], 3, 2, &cid).unwrap();
        for si in [0u16, 1, 3] {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        cs.store_shard("srv", &cid, 2, 3, 2, 0, StorageTier::Standard, b"planted").unwrap();
        cs.store_shard("srv", &cid, 4, 3, 2, 0, StorageTier::Standard, &forged[4]).unwrap();
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert!(matches!(planned, Ok(LocalShards::Done(_))), "three real copies did not rebuild it: {:?}", planned.as_ref().err());
        for si in 0..5u16 {
            assert!(held_is(&cid, si, &shards[si as usize]), "HOL-SEC-117: planted copy {si} outlived the rebuild that proved its content");
        }
        // A planted write is refused outright while its manifest is held.
        let (fresh, fresh_shards) = erasure_file(&store, &carol, "m-carol2", &[5u8; 900]);
        cs.save_manifest("srv", "srv-general", &fresh).unwrap();
        assert!(shard_bytes_refused(&cs, &fresh.content_id, 2, b"planted", false).is_some(), "HOL-SEC-117: a planted write landed");

        // Every index planted before the manifest came: nothing rebuilds until the answers
        // we ask for, staged beside the planted copies, prove the content.
        let cid = fresh.content_id.clone();
        store.set_file_content_id("m-carol2", &cid).unwrap();
        for si in 0..4u16 {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, b"planted").unwrap();
        }
        // A copy of this content under another split (another manifest's upload) stays.
        let other_split = crate::vault::erasure::encode(&rebuilt_ciphertext(&fresh, &fresh_shards), 5, 3, &cid).unwrap();
        cs.store_shard("srv", &cid, 4, 5, 3, 0, StorageTier::Standard, &other_split[4]).unwrap();
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert!(
            matches!(&planned, Ok(LocalShards::Need(ShardsToPull { have: 0, need: 3, missing, .. })) if missing.len() == 5),
            "the planted copies were not set aside for a pull: {:?}",
            planned.as_ref().err(),
        );
        for si in 0..4u16 {
            assert!(held_is(&cid, si, b"planted"), "an unproven pin deleted a held copy");
            assert!(slot_contested(&cs, &cid, si));
            let gate = |staged| shard_write_refused(&states, &cs, &carol, "srv", &cid, si, &local, 8, staged, false);
            assert_eq!(gate(false), Some("that shard is already held"), "an unasked copy got past a held one");
            assert_eq!(gate(true), None, "HOL-SEC-117: the answer we asked for was refused as already held");
        }
        for si in 0..3u16 {
            cs.stage_shard(&cid, si, &fresh_shards[si as usize]).unwrap();
        }
        let missing = shards_still_missing(&states, &vault, "srv", &cid, &db, &pass).unwrap();
        assert_eq!(missing.have, 3, "the sweep did not count the staged answers");
        let planned = local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass);
        assert!(matches!(planned, Ok(LocalShards::Done(_))), "the staged answers did not rebuild it: {:?}", planned.as_ref().err());
        for si in 0..4u16 {
            assert!(held_is(&cid, si, &fresh_shards[si as usize]), "HOL-SEC-117: planted copy {si} outlived the proof");
            assert!(!cs.has_staged(&cid, si), "a staged answer outlived the rebuild");
        }
        assert!(held_is(&cid, 4, &other_split[4]), "a copy of the content under another split was deleted");
    }

    /// A press parked on an ask is told the vault has nothing to pull by once its wait
    /// ends, a second press on the card takes the first one's place, and at most
    /// `MAX_PRESSES` wait at once.
    #[test]
    fn a_parked_press_ends_unvaulted_past_its_wait() {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let _store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let mut asks = ShardAsks::default();
        let press = || tokio::sync::oneshot::channel::<super::super::VaultCardPress>();
        let (first, mut first_heard) = press();
        park_press(&mut asks, "f-card", Some(first));
        let (second, mut second_heard) = press();
        park_press(&mut asks, "f-card", Some(second));
        assert_eq!(first_heard.try_recv().ok(), Some(super::super::VaultCardPress::NotVaulted), "a replaced press was left waiting");
        assert!(due_presses(&mut asks, &db, &pass).is_empty() && second_heard.try_recv().is_err(), "a press ended inside its wait");
        asks.presses.get_mut("f-card").unwrap().1 -= PRESS_WAIT;
        assert!(due_presses(&mut asks, &db, &pass).is_empty());
        assert_eq!(second_heard.try_recv().ok(), Some(super::super::VaultCardPress::NotVaulted), "a press past its wait was never answered");
        assert!(asks.presses.is_empty());

        let mut heard: Vec<_> = (0..MAX_PRESSES)
            .map(|i| {
                let (reply, heard) = press();
                park_press(&mut asks, &format!("f-{i}"), Some(reply));
                heard
            })
            .collect();
        let (over, mut over_heard) = press();
        park_press(&mut asks, "f-over", Some(over));
        assert_eq!(over_heard.try_recv().ok(), Some(super::super::VaultCardPress::NotVaulted), "presses waiting past the cap");
        assert_eq!(asks.presses.len(), MAX_PRESSES);
        assert!(heard.iter_mut().all(|h| h.try_recv().is_err()));
    }

    /// The ciphertext `shards` (split by `manifest`) rebuild.
    fn rebuilt_ciphertext(manifest: &crate::vault::pipeline::VaultManifest, shards: &[Vec<u8>]) -> Vec<u8> {
        let packed: Vec<Option<Vec<u8>>> = shards.iter().cloned().map(Some).collect();
        crate::vault::pipeline::rebuild_ciphertext(manifest, &packed).unwrap()
    }

    /// Download a 34 MB file whose creator split it `k`+`m`; `planted` are other splits of
    /// it the creator stored here before its manifest came.
    fn download_of_a_split(k: usize, m: usize, planted: &[(u16, usize, usize)]) -> (u64, u128) {
        let _g = super::super::resolver::test_lock();
        let (tmp, db, pass) = temp_db();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&db, &pass).expect("init ring");
        let vault = tmp.path().join("vault");
        let mallory = keys(4).1;
        let (states, local) = server_with(&[&mallory], 0);
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        let bytes: Vec<u8> = vec![6u8; crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE as usize];
        let fid = real_card(&store, &mallory, "m-mal", &bytes);
        let (whole, packed) = sealed(&bytes, &mallory, "m-mal");
        let cid = whole.content_id.clone();
        store.link_file_content(&fid, &cid).unwrap();
        let ct = packed.into_iter().next().unwrap().unwrap();
        // Unpooled setup: only the shards a victim would hold are kept.
        for &(si, pk, pm) in planted {
            let shard = crate::vault::erasure::encode(&ct, pk, pm, &cid).unwrap().swap_remove(si as usize);
            assert_eq!(shard_bytes_refused(&cs, &cid, si, &shard, false), None, "a gate stops the planted shard");
            cs.store_shard("srv", &cid, si, pk as u16, pm as u16, bytes.len() as u64, StorageTier::Standard, &shard).unwrap();
        }
        let shards = crate::vault::erasure::encode(&ct, k, m, &cid).unwrap();
        let pins: Vec<String> = shards.iter().map(|s| crate::vault::content_store::content_id(s)).collect();
        let manifest = crate::vault::pipeline::VaultManifest {
            k: k as u16, m: m as u16, shard_count: (k + m) as u16, shard_hashes: pins, ..whole
        };
        assert_eq!(manifest.shape_refused(), None, "the shape gate stops it");
        cs.save_manifest("srv", "srv-general", &manifest).unwrap();
        for si in 0..k as u16 {
            assert_eq!(shard_bytes_refused(&cs, &cid, si, &shards[si as usize], true), None);
            cs.store_shard("srv", &cid, si, k as u16, m as u16, bytes.len() as u64, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        drop((shards, ct, bytes));
        let t = std::time::Instant::now();
        let (planned, peak) = crate::test_alloc::peak_during(|| {
            local_shards(&states, &vault, "srv", &cid, &local, &Default::default(), &db, &pass)
        });
        let ms = t.elapsed().as_millis();
        assert!(matches!(planned, Ok(LocalShards::Done(_))), "no rebuild: {:?}", planned.as_ref().err());
        ((peak >> 20) as u64, ms)
    }

    /// HOL-SEC-319: the rebuild that proves a file splits it again, so few data shards under
    /// many others would hold many times its size.
    #[test]
    fn the_widest_split_a_manifest_may_name_keeps_a_download_small() {
        let (mb, ms) = download_of_a_split(15, 15, &[(1, 14, 14), (2, 13, 13)]);
        assert!(mb < 400, "a 34 MB download takes {mb} MB and {ms} ms");
    }
}
