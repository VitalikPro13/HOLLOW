//! Moving storage node offers on the wire: what the node sends after a person's choice,
//! a grant change or a roster change, and how it answers what arrives. The gates and
//! rows are `node_offer`'s; this file only signs, routes and tells the app.

use std::collections::HashMap;

use tokio::sync::mpsc;

use super::node_offer::{self as no, Ingested, NodeChoiceStmt, NodeOfferStmt, OwnBody};
use super::olm_lane::{self, NoSession};
use super::types::{HavenMessage, NetworkEvent};
use crate::identity::native_identity::NativeKeypair;
use crate::storage::MessageStore;

type WsCmdTx = tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>;
type RoomPeers = HashMap<String, std::collections::HashSet<String>>;

/// Why a reconcile pass runs, which decides who signs offers in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NodeReconcile {
    /// The person changed something on THIS device: it signs what is due.
    Local,
    /// The periodic pass: only our lowest counted online device signs offers (B4), so
    /// siblings do not each re-sign the same withdraw or re-offer.
    Timer,
    /// The app started after a push fetch kept offers: answers and re-answers only, no
    /// offers before this device's view has caught up with its siblings.
    AnswersOnly,
}

/// One thing to send: a carried envelope (JSON) to another identity through the DM
/// fan-out (its roster gate, its devices, and our own devices as the echo), or to our
/// own devices only.
#[derive(Debug)]
pub(crate) enum Out {
    ToIdentity { master: String, json: String },
    ToOwnDevices { msg: Box<HavenMessage> },
}

fn carried(msg: &HavenMessage) -> Option<String> {
    olm_lane::carried_json(msg)
}

/// The stamp of an own setting: past every own setting of that kind we hold.
fn own_stamp(store: &MessageStore, kind: &str) -> i64 {
    let held = store.node_own_list(kind).iter().map(|(_, at, _)| *at).max().unwrap_or(0);
    let now = super::frame_auth::change_stamp_ms();
    now.max(held.saturating_add(1).min(super::frame_auth::stamp_ceiling(now)))
}

/// A person changed one of our own node settings on this device.
pub(crate) fn set_own(store: &MessageStore, device: &NativeKeypair, local_master: &str, body: OwnBody) -> Result<Vec<Out>, String> {
    let kind = body.kind();
    let stmt = no::sign_own(device, local_master, body, own_stamp(store, kind));
    if !matches!(no::ingest_own(store, local_master, &device.peer_id(), &stmt, super::frame_auth::seal_stamp_ms()), Ingested::Stored { .. } | Ingested::Held { .. }) {
        return Err("This setting could not be saved".into());
    }
    let book = no::NodeBook { own: vec![stmt], ..Default::default() };
    Ok(vec![Out::ToOwnDevices { msg: Box::new(HavenMessage::NodeBookSync { book: Box::new(book) }) }])
}

/// Every offer and withdraw due now (design V2 B4), signed, recorded and routed.
pub(crate) fn reconcile(store: &MessageStore, device: &NativeKeypair, local_master: &str, db_path: &str, db_passphrase: &str) -> Vec<Out> {
    forget_ended(store);
    let mut out = Vec::new();
    for (friend, node, held_at) in no::offers_due(store, local_master) {
        let at = no::next_stamp(&friend, held_at, db_path, db_passphrase);
        let stmt = no::sign_offer(device, local_master, &friend, at, node);
        no::record_sent_offer(store, &stmt);
        if let Some(json) = carried(&HavenMessage::NodeOffer { stmt: Box::new(stmt) }) {
            out.push(Out::ToIdentity { master: friend, json });
        }
    }
    out
}

/// Our identity's answer to `owner`'s current offer, made on this device.
pub(crate) fn answer(
    store: &MessageStore,
    device: &NativeKeypair,
    local_master: &str,
    owner: &str,
    accept: bool,
    db_path: &str,
    db_passphrase: &str,
) -> Result<Vec<Out>, String> {
    let row = store.node_in_get(owner).ok_or("No storage box was offered")?;
    let offer = row.offer().filter(|o| o.node.as_ref().and_then(|n| n.digest()).is_some()).ok_or("This storage box offer was withdrawn")?;
    let held_at = row.choice().map_or(0, |c| c.at);
    let at = no::next_stamp(owner, held_at, db_path, db_passphrase);
    let stmt = no::sign_choice(device, local_master, owner, &offer, accept, at);
    no::record_own_choice(store, &stmt);
    Ok(carried(&HavenMessage::NodeChoice { stmt: Box::new(stmt) })
        .map(|json| Out::ToIdentity { master: owner.to_string(), json })
        .into_iter()
        .collect())
}

/// Unanswered offers under our default: `always` and `never` answer now; `ask` returns
/// the owners to notify: once per offer (a new statement, as after a decline, notifies
/// again), at most one per owner a day (N11). The note and profile row stay until answered.
pub(crate) fn defaults_due(
    store: &MessageStore,
    device: &NativeKeypair,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
    now_ms: i64,
) -> (Vec<Out>, Vec<String>) {
    let default = no::offer_default(store, local_master);
    let mut out = Vec::new();
    let mut ask = Vec::new();
    for offer in no::unanswered(store) {
        match default.as_str() {
            "always" | "never" => {
                if let Ok(sent) = answer(store, device, local_master, &offer.owner, default == "always", db_path, db_passphrase) {
                    out.extend(sent);
                }
            }
            _ => {
                if offer_asked(store, &offer) {
                    continue;
                }
                if no::throttle_daily(&format!("ask:{}", offer.owner), now_ms) {
                    let _ = store.save_setting(&asked_key(&offer.owner), &asked_mark(&offer));
                    ask.push(offer.owner);
                }
            }
        }
    }
    (out, ask)
}

fn asked_key(owner: &str) -> String {
    format!("node_offer_asked:{owner}")
}

/// The offer a notification was for: its signing time and node.
fn asked_mark(offer: &no::NodeOfferStmt) -> String {
    let node = offer.node.as_ref().and_then(|n| n.node_id()).unwrap_or_default();
    format!("{}:{node}", offer.at)
}

/// This device already notified about exactly this offer.
fn offer_asked(store: &MessageStore, offer: &no::NodeOfferStmt) -> bool {
    store.load_setting(&asked_key(&offer.owner)).ok().flatten().is_some_and(|m| m == asked_mark(offer))
}

/// Our current statement to `friend` again (B4): a live offer it has not answered, or
/// a withdraw while it is younger than [`no::WITHDRAW_KEEP_MS`].
pub(crate) fn resend_for(store: &MessageStore, friend: &str, now_ms: i64) -> Option<Out> {
    let row = store.node_out_get(friend)?;
    let offer = row.offer()?;
    if no::current_choice(&row).is_some() {
        return None;
    }
    if offer.node.is_none() && now_ms.saturating_sub(offer.at) > no::WITHDRAW_KEEP_MS {
        return None;
    }
    carried(&HavenMessage::NodeOffer { stmt: Box::new(offer) }).map(|json| Out::ToIdentity { master: friend.to_string(), json })
}

/// Our book for one sibling, page by page, through our own inbox so an absent one gets it.
/// It names node endpoints, so only a sibling our roster's authority counts gets it.
pub(crate) fn send_book_to(ws_cmd_tx: &WsCmdTx, sibling: &str, local_master: &str, store: &MessageStore) {
    if no::endpoint_audience(store, local_master, [sibling.to_string()]).is_empty() {
        return;
    }
    let inbox = format!("inbox:{local_master}");
    for page in no::book_pages(store) {
        olm_lane::carry(ws_cmd_tx, sibling, Some(&inbox), &HavenMessage::NodeBookSync { book: Box::new(page) }, NoSession::Queue);
    }
}

/// A choice to `other`'s counted devices through our DM room. Choices carry no address,
/// so the direct carry is enough (no roster gate needed).
fn carry_to_counted(ws_cmd_tx: &WsCmdTx, store: &MessageStore, local_master: &str, other: &str, msg: &HavenMessage) {
    let room = super::dm_room::dm_room_code(local_master, other);
    for d in super::resolver::devices_for(other) {
        if no::counted_for(store, other, &d) {
            olm_lane::carry(ws_cmd_tx, &d, Some(&room), msg, NoSession::Queue);
        }
    }
}

/// [`carry_to_counted`], and the same choice to our own devices.
fn carry_choice(ws_cmd_tx: &WsCmdTx, room_peers: &RoomPeers, store: &MessageStore, local_master: &str, local_device: &str, other: &str, msg: &HavenMessage) {
    carry_to_counted(ws_cmd_tx, store, local_master, other, msg);
    olm_lane::carry_to_every_own_device(ws_cmd_tx, room_peers, local_master, local_device, msg);
}

/// Whether this device signs offers in a periodic pass: it counts, and no counted own
/// device online now has a lower id (B4, N4).
pub(crate) fn leads_offers(store: &MessageStore, room_peers: &RoomPeers, local_master: &str, local_device: &str) -> bool {
    no::counted_for(store, local_master, local_device)
        && super::crypto_handler::online_devices_for(room_peers, local_master)
            .iter()
            .filter(|d| d.as_str() != local_device && no::counted_for(store, local_master, d))
            .all(|d| d.as_str() > local_device)
}

/// Our current answer to each owner the push fetch saw offer again (F1): it could not
/// answer, so the app does, once per owner a day. Unanswered offers are `defaults_due`'s.
pub(crate) fn reanswers_after_fetch(store: &MessageStore, now_ms: i64) -> Vec<Out> {
    let mut out = Vec::new();
    for owner in no::take_offer_dirty(store) {
        let Some(choice) = store.node_in_get(&owner).as_ref().and_then(no::current_choice) else { continue };
        if !no::throttle_daily(&format!("reanswer:{owner}"), now_ms) {
            continue;
        }
        if let Some(json) = carried(&HavenMessage::NodeChoice { stmt: Box::new(choice) }) {
            out.push(Out::ToIdentity { master: owner, json });
        }
    }
    out
}

/// The answers we owe now (defaults), carried from a receive handler.
fn carry_outs(ws_cmd_tx: &WsCmdTx, room_peers: &RoomPeers, store: &MessageStore, local_master: &str, local_device: &str, outs: Vec<Out>) {
    for o in outs {
        let Out::ToIdentity { master, json } = o else { continue };
        if let Ok(super::types::MessageEnvelope::Carried { msg, .. }) = serde_json::from_str(&json) {
            carry_choice(ws_cmd_tx, room_peers, store, local_master, local_device, &master, &msg);
        }
    }
}

/// A `NodeOffer` arrived (Olm, from `sender`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn on_offer(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &WsCmdTx,
    room_peers: &RoomPeers,
    device: &NativeKeypair,
    local_master: &str,
    sender: &str,
    stmt: NodeOfferStmt,
    frame_ts_ms: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let other = if stmt.owner == local_master { stmt.friend.clone() } else { stmt.owner.clone() };
    match no::ingest_offer(&store, local_master, sender, &stmt, frame_ts_ms) {
        Ingested::Stored { answer_due } => {
            let _ = event_tx.send(NetworkEvent::NodeLinkChanged { peer: other.clone() }).await;
            if answer_due && stmt.friend == local_master {
                let now = super::types::now_ms();
                let (outs, ask) = defaults_due(&store, device, local_master, db_path, db_passphrase, now);
                carry_outs(ws_cmd_tx, room_peers, &store, local_master, &device.peer_id(), outs);
                for owner in ask {
                    let _ = event_tx.send(NetworkEvent::NodeOfferReceived { owner }).await;
                }
            }
        }
        // The owner re-sent an offer we answered: our answer goes to ITS counted devices,
        // never to the sender alone, which may be our own sibling forwarding the offer.
        Ingested::Held { reanswer: Some(choice) } => {
            if stmt.friend == local_master && no::throttle_daily(&format!("reanswer:{other}"), super::types::now_ms()) {
                carry_to_counted(ws_cmd_tx, &store, local_master, &other, &HavenMessage::NodeChoice { stmt: Box::new(choice) });
            }
        }
        Ingested::Held { reanswer: None } => {}
        Ingested::Foreign => {}
        Ingested::Refused(why) => hollow_log!("[HOLLOW-SECURITY] Dropped a storage node offer from {sender}: {why}"),
    }
}

/// A `NodeChoice` arrived.
pub(crate) async fn on_choice(
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_master: &str,
    sender: &str,
    stmt: NodeChoiceStmt,
    frame_ts_ms: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let other = if stmt.owner == local_master { stmt.friend.clone() } else { stmt.owner.clone() };
    match no::ingest_choice(&store, local_master, sender, &stmt, frame_ts_ms) {
        Ingested::Stored { .. } => {
            let _ = event_tx.send(NetworkEvent::NodeLinkChanged { peer: other }).await;
        }
        Ingested::Foreign => {
            if no::record_foreign_node_offer(&store, &other, super::types::now_ms()) {
                hollow_log!("[HOLLOW-SECURITY] A friend answered a storage node offer our devices never made: alerting");
                let _ = event_tx.send(NetworkEvent::NodeForeignOffer { friend: other }).await;
            }
        }
        Ingested::Held { .. } => {}
        Ingested::Refused(why) => hollow_log!("[HOLLOW-SECURITY] Dropped a storage node choice from {sender}: {why}"),
    }
}

/// A `NodeBookSync` page from one of our own devices.
pub(crate) async fn on_book(
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_master: &str,
    sender: &str,
    book: no::NodeBook,
    frame_ts_ms: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    // Every own setting, not the node alone: Settings signs the grants it shows back whole,
    // so a sibling's change it does not re-read is undone by the next press here.
    let settings = |s: &MessageStore| (no::own_node(s, local_master), no::grants(s, local_master), no::offer_default(s, local_master));
    let before = settings(&store);
    if !no::ingest_book(&store, local_master, sender, &book, frame_ts_ms) {
        return;
    }
    if settings(&store) != before {
        let _ = event_tx.send(NetworkEvent::OwnNodeChanged { by_device: sender.to_string() }).await;
    }
    let mut peers: Vec<String> = book.offers.iter().map(|o| if o.owner == local_master { o.friend.clone() } else { o.owner.clone() }).collect();
    peers.extend(book.choices.iter().map(|c| if c.owner == local_master { c.friend.clone() } else { c.owner.clone() }));
    peers.sort();
    peers.dedup();
    for peer in peers {
        let _ = event_tx.send(NetworkEvent::NodeLinkChanged { peer }).await;
    }
}

/// A `NodeHealth` note.
pub(crate) async fn on_health(
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_master: &str,
    sender: &str,
    note: no::NodeHealthNote,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let Some(news) = no::take_health(&store, local_master, sender, &note, super::types::now_ms()) else { return };
    if news.wait_ms == 0 {
        let _ = event_tx.send(NetworkEvent::NodeLinkChanged { peer: news.friend }).await;
        return;
    }
    // Weak: a notice still to come never keeps a stopped node's event stream open.
    let tx = event_tx.downgrade();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(news.wait_ms)).await;
        // Before the event: a change from here on asks for a notice of its own.
        no::health_notice_left(&news.friend, &note.side);
        if let Some(tx) = tx.upgrade() {
            let _ = tx.send(NetworkEvent::NodeLinkChanged { peer: news.friend }).await;
        }
    });
}

/// At start: what a stopped node of this process still had to announce.
pub(crate) fn announce_owed_health(event_tx: &mpsc::Sender<NetworkEvent>) {
    for peer in no::take_owed_notices() {
        let _ = event_tx.try_send(NetworkEvent::NodeLinkChanged { peer });
    }
}

/// The push fetch's part (gates 1 and 2): keep what verifies, send nothing. An offer
/// the app must answer, or answer again, is noted for its next start (B9).
pub(crate) fn fetch_keep(store: &MessageStore, local_master: &str, sender: &str, msg: &HavenMessage, at_ms: i64) {
    match msg {
        HavenMessage::NodeOffer { stmt } if stmt.friend == local_master => {
            if matches!(
                no::ingest_offer(store, local_master, sender, stmt, at_ms),
                Ingested::Stored { answer_due: true } | Ingested::Held { reanswer: Some(_) }
            ) {
                no::note_offer_dirty(store, &stmt.owner);
            }
        }
        HavenMessage::NodeOffer { stmt } => {
            no::ingest_offer(store, local_master, sender, stmt, at_ms);
        }
        HavenMessage::NodeChoice { stmt }
            if stmt.owner == local_master && no::ingest_choice(store, local_master, sender, stmt, at_ms) == Ingested::Foreign =>
        {
            no::record_foreign_node_offer(store, &stmt.friend, super::types::now_ms());
        }
        _ => {}
    }
}

type CmdTx = mpsc::Sender<super::types::NodeCommand>;

/// The event loop's storage node commands, each future built here: a debug poll frame
/// keeps a copy of every future built in it, and the event loop's sits near the bottom
/// of the worker stack (`swarm::BoxedStep`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn command_step<'a>(
    cmd: super::types::NodeCommand,
    olm: &'a mut crate::crypto::OlmManager,
    crypto_store: &'a crate::crypto::CryptoStore,
    event_tx: &'a mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &'a WsCmdTx,
    cmd_tx: &'a CmdTx,
    room_peers: &'a RoomPeers,
    pending_messages: &'a mut HashMap<String, Vec<String>>,
    key_request_in_flight: &'a mut HashMap<String, std::time::Instant>,
    local_master: &'a str,
    device: &'a NativeKeypair,
    device_peer_id: &'a str,
    db_path: &'a str,
    db_passphrase: &'a str,
) -> super::swarm::BoxedStep<'a> {
    use super::types::NodeCommand;
    Box::pin(async move {
        let lease = || MessageStore::lease(db_path, db_passphrase);
        let mut after = None;
        let (outs, reply, ask) = match cmd {
            NodeCommand::NodeOwnSet { body, reply } => {
                let outs = lease().and_then(|store| set_own(&store, device, local_master, body));
                if outs.is_ok() {
                    after = Some(NodeCommand::NodeOffersReconcile { why: NodeReconcile::Local });
                }
                (outs, Some(reply), Vec::new())
            }
            NodeCommand::NodeOfferAnswer { owner, accept, reply } => {
                let outs = lease().and_then(|store| answer(&store, device, local_master, &owner, accept, db_path, db_passphrase));
                if outs.is_ok() {
                    let _ = event_tx.send(NetworkEvent::NodeLinkChanged { peer: owner }).await;
                }
                (outs, Some(reply), Vec::new())
            }
            NodeCommand::NodeOffersReconcile { why } => match lease() {
                Ok(store) => {
                    let signs = match why {
                        NodeReconcile::Local => true,
                        NodeReconcile::Timer => leads_offers(&store, room_peers, local_master, device_peer_id),
                        NodeReconcile::AnswersOnly => false,
                    };
                    let mut outs = if signs { reconcile(&store, device, local_master, db_path, db_passphrase) } else { Vec::new() };
                    let now = super::types::now_ms();
                    if why == NodeReconcile::Timer && signs {
                        health_tick(cmd_tx, device_peer_id, local_master, db_path, db_passphrase, now);
                    }
                    let (answers, ask) = defaults_due(&store, device, local_master, db_path, db_passphrase, now);
                    outs.extend(answers);
                    outs.extend(reanswers_after_fetch(&store, now));
                    // Whom an arrival could not reach: no Olm session yet, or a full queue.
                    if why == NodeReconcile::Timer {
                        send_health(ws_cmd_tx, room_peers, olm, &store, local_master, device_peer_id, None);
                    }
                    (Ok(outs), None, ask)
                }
                Err(_) => (Ok(Vec::new()), None, Vec::new()),
            },
            // The daily throttle is spent only on a statement actually due.
            NodeCommand::NodeOfferResend { friend } => {
                let now = super::types::now_ms();
                let out = lease()
                    .ok()
                    .and_then(|store| resend_for(&store, &friend, now))
                    .filter(|_| no::throttle_daily(&format!("resend:{friend}"), now));
                (Ok(out.into_iter().collect()), None, Vec::new())
            }
            NodeCommand::NodeHealth(send) => {
                if let Ok(store) = lease() {
                    let owner = send.owner.clone();
                    // A download that outlived the address it used never replaces the new one's.
                    if owner.as_deref().is_none_or(|o| uses_node(&store, local_master, o, &send.addr)) {
                        super::blob_place::keep_health(device_peer_id, *send, super::types::now_ms());
                    }
                    send_health(ws_cmd_tx, room_peers, olm, &store, local_master, device_peer_id, owner.as_deref());
                }
                return;
            }
            NodeCommand::NodeHealthMissed { friend } => {
                if let Ok(store) = lease() {
                    send_health(ws_cmd_tx, room_peers, olm, &store, local_master, device_peer_id, Some(&friend));
                }
                return;
            }
            NodeCommand::NodeConnect { endpoint, node_id, token, reply } => {
                // Zeroized from here on, every return included.
                let token = zeroize::Zeroizing::new(token);
                let roster = lease().ok().and_then(|s| super::roster_book::load(&s, local_master));
                spawn_connect(cmd_tx, device, roster, endpoint, node_id, token, reply);
                return;
            }
            NodeCommand::NodeTest { reply } => {
                let now = super::types::now_ms();
                if !test_due(device_peer_id, now) {
                    let _ = reply.send(Ok(()));
                    return;
                }
                let leads = lease().is_ok_and(|s| leads_offers(&s, room_peers, local_master, device_peer_id));
                let tell = test_tells_friends(leads, device_peer_id, now);
                let (cmd_tx, device, master, p, q) =
                    (cmd_tx.clone(), device_peer_id.to_owned(), local_master.to_owned(), db_path.to_owned(), db_passphrase.to_owned());
                tokio::spawn(async move {
                    let Some(send) = super::blob_place::probe_health(&device, &master, &p, &q).await else {
                        let _ = reply.send(Err("No storage box is set".into()));
                        return;
                    };
                    if tell {
                        let _ = cmd_tx.send(NodeCommand::NodeHealth(Box::new(send))).await;
                    }
                    let _ = reply.send(Ok(()));
                });
                return;
            }
            _ => return,
        };
        let ok = outs.as_ref().map(|_| ()).map_err(Clone::clone);
        if let Ok(outs) = outs {
            Box::pin(send_outs(
                olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, room_peers, pending_messages, key_request_in_flight,
                local_master, device, device_peer_id, outs, db_path, db_passphrase,
            ))
            .await;
        }
        if let Some(next) = after {
            let _ = cmd_tx.try_send(next);
        }
        if let Some(reply) = reply {
            let _ = reply.send(ok);
        }
        for owner in ask {
            let _ = event_tx.send(NetworkEvent::NodeOfferReceived { owner }).await;
        }
    })
}

/// Claims or adopts the compared node off the loop, then sets it as ours through
/// `NodeOwnSet`, whose answer is the person's.
fn spawn_connect(
    cmd_tx: &CmdTx,
    device: &NativeKeypair,
    roster: Option<crate::identity::roster::Roster>,
    endpoint: String,
    node_id: String,
    token: zeroize::Zeroizing<String>,
    reply: tokio::sync::oneshot::Sender<Result<(), String>>,
) {
    let (cmd_tx, device) = (cmd_tx.clone(), device.clone());
    tokio::spawn(async move {
        let Some(roster) = roster else {
            let _ = reply.send(Err("This device has no roster to show the box yet".into()));
            return;
        };
        let Some(client) = connect_client(&device.peer_id()) else {
            let _ = reply.send(Err("The storage box client is not running".into()));
            return;
        };
        match super::node_connect::connect(&client, &device, &roster, &endpoint, &node_id, &token, super::types::now_ms()).await {
            Ok(addr) => {
                let target = super::hbp_client::NodeTarget { addr: addr.clone(), own: true };
                let body = no::OwnBody::Node { endpoint: addr.endpoint, key: addr.key, removed: false };
                let (set_tx, set_rx) = tokio::sync::oneshot::channel();
                let set = match cmd_tx.send(super::types::NodeCommand::NodeOwnSet { body, reply: set_tx }).await {
                    Ok(()) => set_rx.await.unwrap_or_else(|_| Err("Hollow stopped before it got an answer".into())),
                    Err(_) => Err("Hollow stopped before it got an answer".into()),
                };
                // The person compared this very key again: a flap of the address that
                // marked it as changed no longer refuses it (F2), and Settings reads the
                // node's own answer at once, never a stale "not answering" (S9 ISSUE A).
                if set.is_ok() {
                    client.trust_again(&target).await;
                }
                let _ = reply.send(set);
            }
            Err(why) => {
                let _ = reply.send(Err(why.to_string()));
            }
        }
    });
}

#[cfg(not(test))]
fn connect_client(_device: &str) -> Option<super::hbp_client::HbpClient> {
    Some(super::hbp_client::shared())
}

#[cfg(test)]
fn connect_client(device: &str) -> Option<super::hbp_client::HbpClient> {
    connect_clients().lock().unwrap_or_else(|p| p.into_inner()).get(device).cloned()
}

#[cfg(test)]
fn connect_clients() -> &'static std::sync::Mutex<HashMap<String, super::hbp_client::HbpClient>> {
    static C: std::sync::OnceLock<std::sync::Mutex<HashMap<String, super::hbp_client::HbpClient>>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

/// The HBP client a harness device connects its node with (tests only).
#[cfg(test)]
pub(crate) fn set_connect_client(device: &str, c: Option<super::hbp_client::HbpClient>) {
    let mut m = connect_clients().lock().unwrap_or_else(|p| p.into_inner());
    match c {
        Some(c) => m.insert(device.to_owned(), c),
        None => m.remove(device),
    };
}

/// Taps on Test connection closer together than this re-read the last look.
const TEST_GAP_MS: i64 = 10_000;

/// Whether a Test connection tap on `device` probes our node now.
pub(crate) fn test_due(device: &str, now_ms: i64) -> bool {
    static LAST: std::sync::OnceLock<std::sync::Mutex<HashMap<String, i64>>> = std::sync::OnceLock::new();
    let mut last = LAST.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner());
    if last.get(device).is_some_and(|t| (0..TEST_GAP_MS).contains(&now_ms.saturating_sub(*t))) {
        return false;
    }
    last.insert(device.to_owned(), now_ms);
    true
}

/// A tap refreshes only this device's own view; its verdict reaches friends only from
/// the leading device, and only as that device's hourly look (R-SN-31), so a phone on a
/// network that cannot reach the node never contradicts the leader.
pub(crate) fn test_tells_friends(leads: bool, device: &str, now_ms: i64) -> bool {
    leads && super::blob_place::health_due(device, now_ms)
}

/// The leading device's hourly look at our own node (D11): probed off the loop, and the
/// verdict comes back as `NodeHealth`.
fn health_tick(cmd_tx: &CmdTx, device: &str, local_master: &str, db_path: &str, db_passphrase: &str, now_ms: i64) {
    if !super::blob_place::health_due(device, now_ms) {
        return;
    }
    let (cmd_tx, device, master, p, q) =
        (cmd_tx.clone(), device.to_owned(), local_master.to_owned(), db_path.to_owned(), db_passphrase.to_owned());
    tokio::spawn(async move {
        let Some(send) = super::blob_place::probe_health(&device, &master, &p, &q).await else { return };
        let _ = cmd_tx.send(super::types::NodeCommand::NodeHealth(Box::new(send))).await;
    });
}

/// The friends an owner health note reaches (`only`: that one, if it is among them):
/// granted, and their answer to our live offer of this very address is an accept (a decline
/// or no answer learns nothing of our node).
pub(crate) fn health_audience(store: &MessageStore, local_master: &str, addr: &no::NodeAddr, only: Option<&str>) -> Vec<String> {
    no::grantees(store, local_master)
        .into_iter()
        .filter(|f| only.is_none_or(|o| o == f))
        .filter(|f| {
            let Some(row) = store.node_out_get(f) else { return false };
            let names = row.offer().and_then(|o| o.node).as_ref() == Some(addr);
            names && no::current_choice(&row).is_some_and(|c| c.accept && no::counted_for(store, f, &c.by))
        })
        .collect()
}

/// Whether we use `owner`'s node at exactly this address now.
fn uses_node(store: &MessageStore, local_master: &str, owner: &str, addr: &no::NodeAddr) -> bool {
    addr.node_id().and_then(|id| no::usable(store, local_master, owner, &id)).as_ref() == Some(addr)
}

/// Tell the online counted devices of `only` (or of every friend) the kept verdicts they
/// have not heard: on our own node while we lead, to the friends who accepted that address;
/// from a real download, to the node's owner while we use that address. A device with no
/// session is not told and not stamped.
pub(crate) fn send_health(
    ws_cmd_tx: &WsCmdTx,
    room_peers: &RoomPeers,
    olm: &crate::crypto::OlmManager,
    store: &MessageStore,
    local_master: &str,
    device: &str,
    only: Option<&str>,
) {
    let now = super::types::now_ms();
    for (send, age_ms) in super::blob_place::kept_health(device, only, now) {
        let (side, friends) = match &send.owner {
            Some(owner) if uses_node(store, local_master, owner, &send.addr) => ("friend", vec![owner.clone()]),
            None if leads_offers(store, room_peers, local_master, device) => ("owner", health_audience(store, local_master, &send.addr, only)),
            _ => continue,
        };
        let note = no::NodeHealthNote { addr: send.addr.digest().unwrap_or_default(), side: side.into(), ok: send.ok, age_ms };
        let Some(json) = carried(&HavenMessage::NodeHealth { note: Box::new(note) }) else { continue };
        for friend in friends {
            let mut to = super::crypto_handler::online_devices_for(room_peers, &friend);
            to.retain(|d| olm.has_session(d) && super::blob_place::health_unheard(device, d, &send, now));
            for d in no::endpoint_audience(store, &friend, to) {
                olm_lane::carry_json(ws_cmd_tx, &d, None, json.clone(), NoSession::DropQuiet);
                super::blob_place::note_health_told(device, &d, &send, now);
            }
        }
    }
}

/// At start: offers the push fetch kept while the app was closed are answered now.
pub(crate) fn answer_after_fetch(cmd_tx: &CmdTx, db_path: &str, db_passphrase: &str) {
    if MessageStore::lease(db_path, db_passphrase).is_ok_and(|s| !no::dirty_owners(&s).is_empty()) {
        let _ = cmd_tx.try_send(super::types::NodeCommand::NodeOffersReconcile { why: NodeReconcile::AnswersOnly });
    }
}

/// A device of a friend joined our DM room: our offer to that friend may be due again.
pub(crate) fn friend_device_joined(cmd_tx: &CmdTx, local_master: &str, device: &str, room: &str) {
    let friend = super::resolver::resolve(device);
    if friend != local_master && room == super::dm_room::dm_room_code(local_master, &friend) {
        let _ = cmd_tx.try_send(super::types::NodeCommand::NodeOfferResend { friend });
    }
}

/// Devices came on screen in `room`, or we did and found them there: a friend's in our DM
/// room hears the verdicts it was away for. The RAM books answer first, so a big server
/// room costs nothing.
pub(crate) fn health_for_arrivals<'a>(cmd_tx: &CmdTx, local_master: &str, local_device: &str, arrived: impl Iterator<Item = &'a String> + Clone, room: &str) {
    let Some(friend) = arrived.clone().map(|d| super::resolver::resolve(d)).find(|m| m != local_master) else { return };
    let now = super::types::now_ms();
    let kept = super::blob_place::kept_health(local_device, Some(&friend), now);
    let missed = arrived.into_iter().any(|d| kept.iter().any(|(send, _)| super::blob_place::health_unheard(local_device, d, send, now)));
    if missed && room == super::dm_room::dm_room_code(local_master, &friend) {
        let _ = cmd_tx.try_send(super::types::NodeCommand::NodeHealthMissed { friend });
    }
}

/// Send what [`reconcile`], [`answer`], [`set_own`] or [`resend_for`] produced: to another
/// identity through the DM fan-out (its roster gate, N4; our own devices get the echo),
/// to our own devices through our inbox.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_outs(
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &WsCmdTx,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    room_peers: &RoomPeers,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    local_master: &str,
    device: &NativeKeypair,
    device_peer_id: &str,
    outs: Vec<Out>,
    db_path: &str,
    db_passphrase: &str,
) {
    for o in outs {
        match o {
            Out::ToIdentity { master, json } => {
                super::message_ops::fan_out_dm_envelope(
                    olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, room_peers, pending_messages, key_request_in_flight,
                    local_master, device, device_peer_id, &master, &json, None, db_path, db_passphrase,
                )
                .await;
            }
            Out::ToOwnDevices { msg } => {
                if let Ok(store) = MessageStore::lease(db_path, db_passphrase) {
                    carry_to_counted_own_devices(ws_cmd_tx, room_peers, &store, local_master, device_peer_id, &msg);
                }
            }
        }
    }
}

/// [`olm_lane::carry_to_every_own_device`] for what names a node endpoint: only our own
/// devices our roster's authority counts (present directly, the rest via our inbox).
pub(crate) fn carry_to_counted_own_devices(ws_cmd_tx: &WsCmdTx, room_peers: &RoomPeers, store: &MessageStore, local_master: &str, local_device: &str, msg: &HavenMessage) {
    let Some(json) = carried(msg) else { return };
    let present = super::crypto_handler::online_devices_for(room_peers, local_master);
    let inbox = format!("inbox:{local_master}");
    let ours = super::resolver::devices_for(local_master).into_iter().chain(present.iter().cloned()).filter(|d| d != local_device);
    let mut targets = no::endpoint_audience(store, local_master, ours);
    targets.sort();
    targets.dedup();
    for device in targets {
        let room = (!present.contains(&device)).then_some(inbox.as_str());
        olm_lane::carry_json(ws_cmd_tx, &device, room, json.clone(), NoSession::Queue);
    }
}

/// The devices a DM fan-out may hand `envelope_json` to: all of `devices`, unless it is
/// a node offer, which reaches only the devices of `identity` its roster counts.
pub(crate) fn offer_envelope_audience(envelope_json: &str, identity: &str, devices: Vec<String>, db_path: &str, db_passphrase: &str) -> Vec<String> {
    let is_offer = envelope_json.contains("\"node_offer\"")
        && matches!(
            serde_json::from_str::<super::types::MessageEnvelope>(envelope_json),
            Ok(super::types::MessageEnvelope::Carried { msg, .. }) if matches!(*msg, HavenMessage::NodeOffer { .. })
        );
    if !is_offer {
        return devices;
    }
    match MessageStore::lease(db_path, db_passphrase) {
        Ok(store) => no::endpoint_audience(&store, identity, devices),
        Err(_) => Vec::new(),
    }
}

/// Forget offers from identities that are no longer accepted, unblocked friends, and our
/// withdrawn offers to former friends once nothing needs them.
pub(crate) fn forget_ended(store: &MessageStore) {
    no::forget_withdrawn(store, super::types::now_ms());
    for row in store.node_in_list() {
        let ended = super::blocklist::is_blocked(&row.friend)
            || store.get_friend_status(&row.friend).ok().flatten().as_deref() != Some("accepted");
        if ended {
            let _ = store.node_in_delete(&row.friend);
        }
    }
}
