//! Storage node offers between friends (storage nodes phase 1, S3): our own node
//! setting, who may use it, our default for incoming offers, the offers friends made us,
//! and the node link with one friend. Every change goes through the running node, which
//! signs it with this device's key and tells our other devices.

use flutter_rust_bridge::frb;

use super::network::{get_local_peer_id, get_node, get_runtime};
use super::storage::get_store;
use crate::node;
use crate::node::node_offer::{self as no, OwnBody};

pub struct OwnNodeFfi {
    pub endpoint: String,
    /// The node's short public name (`node_id`).
    pub node_id: String,
    /// The node id as `hollow-blobd` prints it, in groups of four.
    pub fingerprint: String,
}

pub struct NodeGrantsFfi {
    /// "none" | "all" | "picked".
    pub mode: String,
    /// The picked friends: offered under "picked", kept under the other modes.
    pub picks: Vec<String>,
    /// The friends left out: under "all" everyone else, later friends too, gets an
    /// offer; kept under the other modes.
    pub left_out: Vec<String>,
}

pub struct IncomingOfferFfi {
    pub owner: String,
    /// Host only, for display.
    pub host: String,
    /// "ask" | "accepted" | "declined".
    pub state: String,
    /// When the owner signed the offer (ms): where the chat places its note.
    pub at_ms: i64,
}

/// The node link with one friend, both ways.
pub struct NodeLinkFfi {
    /// We offer our node to them.
    pub we_offer: bool,
    /// Their answer to our offer: None until they answer.
    pub they_accepted: Option<bool>,
    /// They offer their node to us.
    pub they_offer: bool,
    /// Our identity's answer to their offer, as this device applies it.
    pub we_accepted: Option<bool>,
    /// Last health bits heard from them (owner side, friend side), RAM only.
    pub their_owner_ok: Option<bool>,
    pub their_friend_ok: Option<bool>,
    /// Our own node answers under its key and holds what we probed, as this device last
    /// saw it; None before a look.
    pub our_node_ok: Option<bool>,
    /// This device reached their node on its last real download from it; None before
    /// one. Never probed for this: no contact with a friend's node but a download.
    pub we_reach_theirs: Option<bool>,
    /// That download found their node's name resolving into a home network, which a
    /// friend's app never dials.
    pub their_node_home: bool,
    /// Hosts only, for display.
    pub our_host: String,
    pub their_host: String,
}

fn with_store<T>(f: impl FnOnce(&crate::storage::MessageStore) -> Result<T, String>) -> Result<T, String> {
    let store = get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let ms = guard.as_ref().ok_or("Message store is not open")?;
    f(ms)
}

fn local_master() -> Result<String, String> {
    get_local_peer_id().ok_or_else(|| "Node is not running".to_string())
}

fn ask_node(make: impl FnOnce(tokio::sync::oneshot::Sender<Result<(), String>>) -> node::NodeCommand) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let (tx, rx) = tokio::sync::oneshot::channel();
    get_runtime().block_on(async move {
        cmd_tx.send(make(tx)).await.map_err(|e| format!("Failed to send command: {e}"))?;
        rx.await.map_err(|_| "Hollow stopped before it got an answer".to_string())?
    })
}

fn set_own(body: OwnBody) -> Result<(), String> {
    ask_node(|reply| node::NodeCommand::NodeOwnSet { body, reply })
}

fn host_of(endpoint: &str) -> String {
    reqwest::Url::parse(endpoint).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
}

fn fingerprint_of(n: &no::NodeAddr) -> String {
    n.key_bytes().map(|k| node::hbp_auth::node_fingerprint(&k)).unwrap_or_default()
}

#[frb(sync)]
pub fn storage_node_own() -> Result<Option<OwnNodeFfi>, String> {
    let me = local_master()?;
    with_store(|s| {
        Ok(no::own_node(s, &me).map(|n| OwnNodeFfi {
            node_id: n.node_id().unwrap_or_default(),
            fingerprint: fingerprint_of(&n),
            endpoint: n.endpoint,
        }))
    })
}

/// What a node at an address the person typed says it is, before anything is trusted.
pub struct NodeProbeFfi {
    /// The address in the form it is kept.
    pub endpoint: String,
    pub node_id: String,
    pub fingerprint: String,
    /// Some identity holds it already: no setup token is asked for, and only a node that
    /// already serves our roster connects.
    pub claimed: bool,
    /// The key our identity already uses (a new address for our node).
    pub same_as_ours: bool,
}

/// Reads the key the node at `endpoint` names and proves it with a status signed over our
/// own challenge. Settings shows its fingerprint to compare; nothing is trusted here.
#[frb]
pub fn storage_node_probe(endpoint: String) -> Result<NodeProbeFfi, String> {
    let me = local_master()?;
    let client = node::hbp_client::shared();
    let probed = get_runtime()
        .block_on(async move { node::node_connect::probe(&client, &endpoint, node::types::now_ms()).await })
        .map_err(|e| e.to_string())?;
    let ours = with_store(|s| Ok(no::own_node(s, &me)))?;
    Ok(NodeProbeFfi {
        node_id: probed.addr.node_id().unwrap_or_default(),
        fingerprint: fingerprint_of(&probed.addr),
        claimed: probed.claimed,
        same_as_ours: ours.is_some_and(|o| o.key == probed.addr.key),
        endpoint: probed.addr.endpoint,
    })
}

/// Makes the node the person compared ours: `node_id` is the one whose fingerprint was
/// shown, `token` the setup token for an unclaimed node (empty for one of ours). A key
/// that changed since the probe is refused.
#[frb]
pub fn storage_node_connect(endpoint: String, node_id: String, token: String) -> Result<(), String> {
    ask_node(|reply| node::NodeCommand::NodeConnect { endpoint, node_id, token, reply })
}

/// Probes our own node now; read `storage_node_own_health` after.
#[frb]
pub fn storage_node_test() -> Result<(), String> {
    ask_node(|reply| node::NodeCommand::NodeTest { reply })
}

/// The friends whose answer to our live offer of our current node is an accept.
#[frb(sync)]
pub fn storage_node_friends_using() -> Result<Vec<String>, String> {
    let me = local_master()?;
    with_store(|s| {
        let Some(ours) = no::own_node(s, &me) else { return Ok(Vec::new()) };
        Ok(node::node_offer_wire::health_audience(s, &me, &ours, None))
    })
}

/// `friend` reported answering an offer our identity never made, and the alert was not
/// dismissed since.
#[frb(sync)]
pub fn storage_node_foreign_offer(friend: String) -> Result<bool, String> {
    with_store(|s| Ok(no::foreign_offer_alert(s, &friend)))
}

#[frb(sync)]
pub fn storage_node_dismiss_foreign_offer(friend: String) -> Result<(), String> {
    with_store(|s| {
        no::dismiss_foreign_offer_alert(s, &friend);
        Ok(())
    })
}

/// Forget our node on every device of ours; friends it was offered to are told.
#[frb]
pub fn storage_node_remove_own() -> Result<(), String> {
    set_own(OwnBody::Node { endpoint: String::new(), key: String::new(), removed: true })
}

#[frb(sync)]
pub fn storage_node_grants() -> Result<NodeGrantsFfi, String> {
    let me = local_master()?;
    with_store(|s| {
        let g = no::grants(s, &me);
        Ok(NodeGrantsFfi { mode: g.mode, picks: g.picks, left_out: g.left_out })
    })
}

/// Both lists are kept whatever the mode: `picks` counts under "picked", `left_out`
/// under "all", and a switch back finds its list as it was.
#[frb]
pub fn storage_node_set_grants(mode: String, picks: Vec<String>, left_out: Vec<String>) -> Result<(), String> {
    set_own(no::grants_body(mode, picks, left_out))
}

/// "ask" | "always" | "never".
#[frb(sync)]
pub fn storage_node_offer_default() -> Result<String, String> {
    let me = local_master()?;
    with_store(|s| Ok(no::offer_default(s, &me)))
}

#[frb]
pub fn storage_node_set_offer_default(value: String) -> Result<(), String> {
    set_own(OwnBody::Default { value })
}

#[frb(sync)]
pub fn storage_node_incoming_offers() -> Result<Vec<IncomingOfferFfi>, String> {
    with_store(|s| {
        Ok(s
            .node_in_list()
            .into_iter()
            .filter_map(|row| {
                let offer = row.offer()?;
                let node = offer.node.as_ref()?;
                let host = Some(host_of(&node.endpoint)).filter(|h| !h.is_empty())?;
                let state = match no::current_choice(&row) {
                    Some(c) if c.accept && row.local_decline_at == 0 => "accepted",
                    Some(_) => "declined",
                    None => "ask",
                };
                Some(IncomingOfferFfi { owner: row.friend, host, state: state.into(), at_ms: row.at })
            })
            .collect())
    })
}

/// Accept or decline `owner`'s current offer, for our whole identity.
#[frb]
pub fn storage_node_answer_offer(owner: String, accept: bool) -> Result<(), String> {
    ask_node(|reply| node::NodeCommand::NodeOfferAnswer { owner, accept, reply })
}

/// Our own node as this device last saw it: answers under its key and holds what was
/// probed. None before a look.
fn own_node_ok(s: &crate::storage::MessageStore, me: &str) -> Option<bool> {
    let target = node::hbp_client::NodeTarget { addr: no::own_node(s, me)?, own: true };
    if node::hbp_client::key_changed(&target) {
        return Some(false);
    }
    node::hbp_client::health(&target).map(|h| h.answers && h.holds != Some(false))
}

#[frb(sync)]
pub fn storage_node_link(friend: String) -> Result<NodeLinkFfi, String> {
    let me = local_master()?;
    with_store(|s| Ok(link_of(s, &me, &friend)))
}

#[cfg(test)]
pub(crate) fn link_for_test(s: &crate::storage::MessageStore, me: &str, friend: &str) -> NodeLinkFfi {
    link_of(s, me, friend)
}

fn link_of(s: &crate::storage::MessageStore, me: &str, friend: &str) -> NodeLinkFfi {
    // An answer counts only for the offer held now (`current_choice`), as `usable` reads it.
    let out = s.node_out_get(friend);
    let our_node = out.as_ref().and_then(|r| r.offer()).and_then(|o| o.node);
    let we_offer = our_node.is_some();
    let they_accepted = out.as_ref().and_then(no::current_choice).map(|c| c.accept);
    let inn = s.node_in_get(friend);
    let they_offer = inn.as_ref().and_then(|r| r.offer()).is_some_and(|o| o.node.is_some());
    let we_accepted = inn
        .as_ref()
        .and_then(|r| no::current_choice(r).map(|c| c.accept && r.local_decline_at == 0));
    let their_node = inn.as_ref().and_then(|r| r.offer()).and_then(|o| o.node);
    // Read from the RAM book the downloads fill; nothing here contacts their node.
    let theirs = their_node
        .clone()
        .filter(|_| we_accepted == Some(true))
        .and_then(|addr| node::hbp_client::health(&node::hbp_client::NodeTarget { addr, own: false }));
    let we_reach_theirs = theirs.as_ref().map(|h| h.reachable);
    let their_node_home = we_reach_theirs == Some(false)
        && their_node.as_ref().is_some_and(|n| node::hbp_client::resolves_home(&n.endpoint) == Some(true));
    NodeLinkFfi {
        we_offer,
        they_accepted,
        they_offer,
        we_accepted,
        their_owner_ok: no::link_health_since(friend, "owner", their_node.as_ref(), theirs.as_ref().map_or(0, |h| h.worked_ms)),
        their_friend_ok: no::link_health(friend, "friend", our_node.as_ref()),
        our_node_ok: own_node_ok(s, me),
        we_reach_theirs,
        their_node_home,
        our_host: no::own_node(s, me).map(|n| host_of(&n.endpoint)).unwrap_or_default(),
        their_host: their_node.map(|n| host_of(&n.endpoint)).unwrap_or_default(),
    }
}

// -- Placing our own files on our node (S7) --

/// One file the person staged, as the route asks it.
pub struct SendRouteAsk {
    pub name: String,
    /// The staged file: over the send limit, Rust reads what kind of file it is (a photo,
    /// raw or sound file past the in-memory clean is refused here, M1).
    pub path: String,
    pub size: u64,
}

/// Where one staged file goes (the one rule, `blob_send::send_route`).
pub struct SendRouteFfi {
    /// Our own storage node takes a copy.
    pub own: bool,
    /// "direct" | "node" | "refused" (over the send limit and not through our node: not sent).
    pub friend: String,
    /// For "refused": over_limit | node_down | node_full | too_big | no_space | no_node |
    /// declined | not_offered | home_only | too_big_to_clean.
    pub why: Option<String>,
    /// For over_limit: the node's file size limit; for too_big_to_clean: the clean's bound.
    pub limit_bytes: Option<u64>,
}

/// One of this device's own placement jobs, as a card shows it (no key, no blob id).
pub struct PlacementFfi {
    pub file_id: String,
    /// queued | uploading | waiting | placed | failed | dropped.
    pub state: String,
    pub why: Option<String>,
    pub sent: u64,
    pub total: u64,
    pub node_only: bool,
    /// A node-only post whose friend has since declined our node: they cannot get it.
    pub friend_declined: bool,
    /// A node-only post whose friend has not answered our node's offer yet (string 16).
    pub friend_unanswered: bool,
}

/// What this device sees of our own node (S8 shows it).
pub struct OwnNodeHealthFfi {
    pub answers: bool,
    pub accepting: bool,
    pub holds: Option<bool>,
    pub reachable: bool,
    pub key_changed: bool,
    /// Friends cannot reach the node's address: an address on a home network, or a name
    /// this device last resolved to one (it may resolve publicly elsewhere).
    pub home_network: bool,
    pub at_ms: i64,
    pub queued: u32,
    pub uploading: u32,
    pub waiting: u32,
    pub failed: u32,
    /// The node's own figures from its newest signed status (the operator sets them).
    pub used_bytes: Option<u64>,
    pub quota_bytes: Option<u64>,
    pub max_file_bytes: Option<u64>,
}

/// A signed status this old still gives Settings its space figures.
const FIGURES_FRESH_MS: i64 = 24 * 60 * 60 * 1000;

/// One extracted frame is a few hundred KB at most.
const POSTER_MAX_BYTES: usize = 8 * 1024 * 1024;

/// What the quit and update guards ask.
pub struct BusyFfi {
    /// Large sends still in their one pass: they start over at the next start.
    pub sealing: u32,
    /// Those of them a quit loses for good: too many of their passes were cut short.
    pub sealing_last_try: u32,
    /// Large sends whose file is ready and waits for the relay or our node: they start over
    /// at the next start too.
    pub waiting: u32,
    /// Node-only posts not yet on our node: nobody gets them until they are.
    pub node_only_copying: u32,
    /// The conversation of the first such post (a master id; ours for Saved messages).
    pub first_peer: Option<String>,
}

fn local_device() -> Result<String, String> {
    super::network::get_local_device_peer_id().ok_or_else(|| "Node is not running".to_string())
}

/// Where each staged file to `peer_id` goes. A status older than ten minutes is read
/// again first (at most five seconds), so the answer is the node's own.
pub fn storage_node_send_routes(peer_id: String, files: Vec<SendRouteAsk>) -> Result<Vec<SendRouteFfi>, String> {
    let (me, device) = (local_master()?, local_device()?);
    let node = with_store(|s| Ok(no::own_node(s, &me)))?;
    if let Some(addr) = node {
        let target = node::hbp_client::NodeTarget { addr, own: true };
        // A node that missed its last ask is asked once more here, so one known to be down
        // refuses a large file as it is picked, not minutes into its send.
        get_runtime().block_on(node::large_send::refresh_target(&target, node::blob_send::STATUS_FRESH_MS, 1));
    }
    let peer = node::resolver::resolve(&peer_id);
    // Large passes already running hold what they still have to write.
    let free = crate::identity::data_dir()
        .ok()
        .and_then(|d| node::disk_space::available(&d))
        .map(|f| f.saturating_sub(node::large_send::others_need(None)));
    with_store(|s| {
        Ok(files
            .into_iter()
            .map(|f| route_ffi(&node::blob_send::staged_route(s, &me, &device, &peer, std::path::Path::new(&f.path), f.size, free)))
            .collect())
    })
}

fn route_ffi(r: &node::blob_send::Route) -> SendRouteFfi {
    use node::blob_send::{FriendPath, RefuseWhy};
    let (friend, why, limit_bytes) = match &r.friend {
        FriendPath::Direct => ("direct", None, None),
        FriendPath::Node => ("node", None, None),
        FriendPath::Refused(w) => {
            let limit = match w {
                RefuseWhy::OverLimit(l) => Some(*l),
                RefuseWhy::TooBigToClean => Some(node::strip_stream::WHOLE_MAX),
                _ => None,
            };
            ("refused", Some(w.as_str().to_owned()), limit)
        }
    };
    SendRouteFfi { own: r.own.is_ok(), friend: friend.to_owned(), why, limit_bytes }
}

/// Try a failed or waiting placement of ours again now.
#[frb(sync)]
pub fn storage_node_retry_placement(file_id: String) -> Result<bool, String> {
    let device = local_device()?;
    let moved = with_store(|s| Ok(s.placement_rearm(&device, &file_id, false)))?;
    if moved {
        node::blob_place::queued(&device);
    }
    Ok(moved)
}

/// This device's own placement jobs for `file_ids` (another device's rows show nothing).
#[frb(sync)]
pub fn storage_node_placements(file_ids: Vec<String>) -> Result<Vec<PlacementFfi>, String> {
    let (me, device) = (local_master()?, local_device()?);
    with_store(|s| {
        Ok(s.placements_shown(&device, &file_ids)
            .into_iter()
            .map(|r| {
                let park = node::blob_place::park_of(&device, &r.node_id).filter(|_| r.state == node::blob_place::QUEUED);
                let (state, why) = match park {
                    Some(p) => (node::blob_place::WAITING.to_owned(), Some(p.why.to_owned())),
                    None => (r.state.clone(), r.why.clone()),
                };
                let answer = if r.node_only { node::blob_send::friend_answer_of(s, &me, &r.fid) } else { None };
                PlacementFfi {
                    file_id: r.fid,
                    state,
                    why,
                    sent: r.sent,
                    total: r.size,
                    node_only: r.node_only,
                    friend_declined: answer == Some(node::blob_send::Answer::Declined),
                    friend_unanswered: answer == Some(node::blob_send::Answer::Unanswered),
                }
            })
            .collect())
    })
}


/// Our own node as this device sees it, and its queue.
#[frb(sync)]
pub fn storage_node_own_health() -> Result<Option<OwnNodeHealthFfi>, String> {
    let (me, device) = (local_master()?, local_device()?);
    with_store(|s| {
        let Some(addr) = no::own_node(s, &me) else { return Ok(None) };
        let target = node::hbp_client::NodeTarget { addr, own: true };
        let h = node::hbp_client::health(&target).unwrap_or_default();
        let status = node::hbp_client::fresh_status_body(&target, FIGURES_FRESH_MS);
        let figure = |k: &str| status.as_ref().and_then(|b| b.get(k)).and_then(|v| v.as_u64());
        let rows = s.placements_open(&device);
        let count = |st: &str| rows.iter().filter(|r| r.kind == "place" && r.state == st).count() as u32;
        let failed = s.placements_failed_count(&device);
        Ok(Some(OwnNodeHealthFfi {
            answers: h.answers,
            accepting: h.accepting,
            holds: h.holds,
            reachable: h.reachable,
            key_changed: node::hbp_client::key_changed(&target),
            home_network: node::hbp_client::own_home_network(&target.addr),
            at_ms: h.at_ms,
            queued: count(node::blob_place::QUEUED),
            uploading: count(node::blob_place::UPLOADING),
            waiting: count(node::blob_place::WAITING),
            failed,
            used_bytes: figure("used_bytes"),
            quota_bytes: figure("quota_bytes"),
            max_file_bytes: figure("max_file_bytes"),
        }))
    })
}

/// How many downloaded files Clear downloads left in place because our node still needs
/// them, in one conversation (`context_type` + `context_id`) or everywhere.
#[frb(sync)]
pub fn storage_node_kept_files(context_type: Option<String>, context_id: Option<String>) -> Result<u32, String> {
    let context = context_type.as_deref().zip(context_id.as_deref());
    with_store(|s| s.files_kept_for_node(context))
}

/// A large send of ours whose post does not exist: still being prepared, or not sent.
pub struct LargeSendFfi {
    pub message_id: String,
    /// The conversation, as the send named it.
    pub peer_id: String,
    pub text: String,
    pub file_name: String,
    pub file_ext: String,
    pub is_image: bool,
    pub size_bytes: u64,
    pub album: Option<String>,
    /// Where its card stands (ms): when it was sent, or when it failed so the person finds it
    /// at the end of the chat. An album's file always keeps its place in the album.
    pub timestamp: i64,
    /// The file it reads, there or not; `None` when its folder is not known in this run.
    pub path: Option<String>,
    /// Why it was not sent (a `FileFailed` code); `None` while it may still go.
    pub failed: Option<String>,
    /// A pass runs now; a pending send without one waits for the connection or its turn, its
    /// file sealed already or not.
    pub running: bool,
    /// The movie's preview is still to come (`storage_node_large_send_preview`), and is cut
    /// once its pass says it runs.
    pub preview_due: bool,
}

/// This device's large sends whose post does not exist, oldest first. Needs no running node.
#[frb]
pub fn storage_node_large_sends() -> Result<Vec<LargeSendFfi>, String> {
    let rows = with_store(|s| s.large_sends())?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let sent_at = r.order_us / 1000;
            LargeSendFfi {
                timestamp: if r.album.is_some() { sent_at } else { r.failed_at.unwrap_or(sent_at).max(sent_at) },
                is_image: node::file_transfer::is_image_mime(&node::file_transfer::mime_from_ext(&r.ext)),
                path: node::large_resume::source_path(&r).map(|p| p.to_string_lossy().into_owned()),
                running: node::large_send::is_working(&r.mid),
                preview_due: r.preview_due,
                message_id: r.mid,
                peer_id: r.peer,
                text: r.text,
                file_name: r.name,
                file_ext: r.ext,
                size_bytes: r.size,
                album: r.album,
                failed: r.failed,
            }
        })
        .collect())
}

/// End a large send whose post does not exist (its card was deleted, or its file is sent
/// again under a new id): nothing sends it after this. False = there was none, so its post
/// may be stored.
#[frb]
pub fn storage_node_end_large_send(message_id: String) -> Result<bool, String> {
    with_store(|s| s.large_send_end(&message_id))
}

/// Whether the post of the large send `message_id` is stored here, on the page a chat shows
/// or not. An error says nothing about it.
#[frb]
pub fn storage_node_large_send_stored(message_id: String) -> Result<bool, String> {
    with_store(|s| s.large_send_stored(&message_id))
}

/// The preview the app cut of the movie `message_id` sends: its size and a still, all `None`
/// when it could cut none. The send waits a moment for it, so it is always answered.
#[frb]
pub fn storage_node_large_send_preview(
    message_id: String,
    width: Option<u32>,
    height: Option<u32>,
    poster: Option<Vec<u8>>,
) -> Result<(), String> {
    let (width, height) = (width.filter(|v| *v > 0), height.filter(|v| *v > 0));
    let still = poster
        .filter(|p| !p.is_empty() && p.len() <= POSTER_MAX_BYTES)
        .and_then(|p| node::file_handler::encode_video_poster(&p));
    let (thumb, w, h) = still.map_or((None, None, None), |(t, w, h)| (Some(t), Some(w), Some(h)));
    let dims = if width.is_some() && height.is_some() { (width, height) } else { (w, h) };
    with_store(|s| s.large_send_preview(&message_id, dims, thumb.as_deref()))?;
    node::large_resume::wake();
    Ok(())
}

/// The folders a phone's file picker copies into, as this run finds them: a large send names
/// its pick relative to them, since an update moves an iPhone app's container.
#[frb(sync)]
pub fn storage_node_pick_folders(documents: Option<String>, temp: Option<String>) {
    node::large_resume::set_pick_folders(documents.map(Into::into), temp.map(Into::into));
}

/// Whether quitting or restarting now would cost a send (Q5).
#[frb(sync)]
pub fn storage_node_busy() -> Result<BusyFfi, String> {
    let device = local_device()?;
    with_store(|s| {
        let open: Vec<_> = s.placements_open(&device).into_iter().filter(|r| r.kind == "place" && r.node_only).collect();
        let first_peer = open.first().and_then(|r| s.get_file_metadata(&r.fid).ok().flatten()).map(|f| node::resolver::resolve(&f.context_id));
        let (sealing, last_try, waiting) = node::large_send::sealing();
        Ok(BusyFfi { sealing: sealing as u32, sealing_last_try: last_try as u32, waiting: waiting as u32, node_only_copying: open.len() as u32, first_peer })
    })
}

/// One stats sample of this device's live calls (every two seconds while in a call):
/// summed outgoing bitrate, the lowest available outgoing bitrate, the worst loss and rtt.
/// Only slows our uploads to our own node; never touches the call.
#[frb(sync)]
pub fn storage_node_call_load(out_bps: u64, avail_out_bps: Option<u64>, loss_out: Option<f64>, rtt_ms: Option<u32>) {
    node::blob_place::note_call_load(node::blob_pace::CallLoad { out_bps, avail_out_bps, loss_out, rtt_ms });
}
