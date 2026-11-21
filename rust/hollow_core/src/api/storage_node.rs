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
}

pub struct NodeGrantsFfi {
    /// "none" | "all" | "picked".
    pub mode: String,
    pub picks: Vec<String>,
}

pub struct IncomingOfferFfi {
    pub owner: String,
    /// Host only, for display.
    pub host: String,
    /// "ask" | "accepted" | "declined".
    pub state: String,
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
        rx.await.map_err(|_| "The node stopped before answering".to_string())?
    })
}

fn set_own(body: OwnBody) -> Result<(), String> {
    ask_node(|reply| node::NodeCommand::NodeOwnSet { body, reply })
}

#[frb(sync)]
pub fn storage_node_own() -> Result<Option<OwnNodeFfi>, String> {
    let me = local_master()?;
    with_store(|s| {
        Ok(no::own_node(s, &me).map(|n| OwnNodeFfi { node_id: n.node_id().unwrap_or_default(), endpoint: n.endpoint }))
    })
}

/// Our node's address and key (hex), once the node is claimed. Our own node may be on a
/// home network; offering it to friends needs a public address.
#[frb]
pub fn storage_node_set_own(endpoint: String, node_key_hex: String) -> Result<(), String> {
    let endpoint = node::node_addr::normalize_typed(&endpoint, false).map_err(|_| "That is not a storage node address".to_string())?;
    set_own(OwnBody::Node { endpoint, key: node_key_hex.to_ascii_lowercase(), removed: false })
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
        let (mode, picks) = no::grants(s, &me);
        Ok(NodeGrantsFfi { mode, picks })
    })
}

#[frb]
pub fn storage_node_set_grants(mode: String, picks: Vec<String>) -> Result<(), String> {
    let mut picks = picks;
    picks.sort();
    picks.dedup();
    set_own(OwnBody::Grants { mode, picks })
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
                let host = reqwest::Url::parse(&node.endpoint).ok()?.host_str()?.to_string();
                let state = match no::current_choice(&row) {
                    Some(c) if c.accept && row.local_decline_at == 0 => "accepted",
                    Some(_) => "declined",
                    None => "ask",
                };
                Some(IncomingOfferFfi { owner: row.friend, host, state: state.into() })
            })
            .collect())
    })
}

/// Accept or decline `owner`'s current offer, for our whole identity.
#[frb]
pub fn storage_node_answer_offer(owner: String, accept: bool) -> Result<(), String> {
    ask_node(|reply| node::NodeCommand::NodeOfferAnswer { owner, accept, reply })
}

#[frb(sync)]
pub fn storage_node_link(friend: String) -> Result<NodeLinkFfi, String> {
    with_store(|s| {
        // An answer counts only for the offer held now (`current_choice`), as `usable` reads it.
        let out = s.node_out_get(&friend);
        let we_offer = out.as_ref().and_then(|r| r.offer()).is_some_and(|o| o.node.is_some());
        let they_accepted = out.as_ref().and_then(no::current_choice).map(|c| c.accept);
        let inn = s.node_in_get(&friend);
        let they_offer = inn.as_ref().and_then(|r| r.offer()).is_some_and(|o| o.node.is_some());
        let we_accepted = inn
            .as_ref()
            .and_then(|r| no::current_choice(r).map(|c| c.accept && r.local_decline_at == 0));
        Ok(NodeLinkFfi {
            we_offer,
            they_accepted,
            they_offer,
            we_accepted,
            their_owner_ok: no::heard_health(&friend, "owner").map(|h| h.0),
            their_friend_ok: no::heard_health(&friend, "friend").map(|h| h.0),
        })
    })
}
