//! Connecting our own storage node from Settings (S8, Q12). The node's key is trusted on
//! first use only through the person: [`probe`] reads the key a node names and proves it
//! signs our challenge, Settings shows its fingerprint to compare with what hollow-blobd
//! printed, and [`connect`] then claims (or, for a node already ours, adopts) exactly the
//! key behind the fingerprint the person confirmed. A key that changed since is refused,
//! never followed; so is a node another identity holds.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::hbp_client::say;
use super::node_offer::{self, NodeAddr};
use super::storage_nodes::{self, NodeTransport, Serves};
use crate::identity::native_identity::NativeKeypair;
use crate::identity::roster::Roster;

/// A probe stands this long; past it the person reads the fingerprint again.
const PROBE_FRESH_MS: i64 = 10 * 60 * 1000;
/// Probes held at once: only the person's own typing makes them.
const PROBE_CAP: usize = 8;

/// Why a connect did not happen, in words Settings shows as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConnectRefused {
    /// No fresh probe of this address: nothing was compared.
    NotChecked,
    /// The address now names another key than the fingerprint the person compared.
    KeyMoved,
    /// The node is unclaimed and needs its setup token.
    NeedsToken,
    BadToken,
    /// The node is claimed and does not take this device: another identity's, or ours and
    /// not one it (or our own roster) counts.
    NotOurs,
    Failed(String),
}

impl std::fmt::Display for ConnectRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ConnectRefused::NotChecked => "Check the box's fingerprint first.",
            ConnectRefused::KeyMoved => {
                "The box answered with a different key than the fingerprint you compared. Check it again."
            }
            ConnectRefused::NeedsToken => "Enter the setup token hollow-blobd printed when you ran it on the box.",
            ConnectRefused::BadToken => "That setup token isn't valid. Copy it again as hollow-blobd printed it.",
            ConnectRefused::NotOurs => {
                "This box doesn't accept this device. If it's yours, approve this device on one you already use. If it isn't, its owner must run hollow-blobd release-owner."
            }
            ConnectRefused::Failed(why) => why,
        })
    }
}

/// A node as a probe found it: its key, proven by a status it signed for us.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Probed {
    pub addr: NodeAddr,
    /// Some identity holds it already (maybe ours).
    pub claimed: bool,
}

/// Address -> (the key its probe proved, when).
type ProbeBook = HashMap<String, ([u8; 32], i64)>;

fn probes() -> &'static Mutex<ProbeBook> {
    static BOOK: OnceLock<Mutex<ProbeBook>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

fn note_probe(endpoint: &str, key: [u8; 32], now_ms: i64) {
    let mut book = probes().lock().unwrap_or_else(|p| p.into_inner());
    if book.len() >= PROBE_CAP
        && !book.contains_key(endpoint)
        && let Some(oldest) = book.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone())
    {
        book.remove(&oldest);
    }
    book.insert(endpoint.to_owned(), (key, now_ms));
}

fn forget_probe(endpoint: &str) {
    probes().lock().unwrap_or_else(|p| p.into_inner()).remove(endpoint);
}

/// The node the person compared: the key the last fresh probe of `endpoint` proved,
/// only when its node id is `node_id`, the one whose fingerprint was shown.
pub(crate) fn compared(endpoint: &str, node_id: &str, now_ms: i64) -> Result<NodeAddr, ConnectRefused> {
    let held = probes().lock().unwrap_or_else(|p| p.into_inner()).get(endpoint).copied();
    let Some((key, _)) = held.filter(|(_, at)| *at <= now_ms && now_ms - at < PROBE_FRESH_MS) else {
        return Err(ConnectRefused::NotChecked);
    };
    if node_offer::node_id(&key) != node_id {
        return Err(ConnectRefused::KeyMoved);
    }
    Ok(NodeAddr { key: hex::encode(key), endpoint: endpoint.to_owned() })
}

/// Canonical form of an address the person typed (our own node: home networks too).
pub(crate) fn typed_endpoint(typed: &str) -> Result<String, ConnectRefused> {
    super::node_addr::normalize_typed(typed, false).map_err(|_| ConnectRefused::Failed(say::ADDRESS.into()))
}

/// Reads the key the node at `typed` names, proves it with a status that key signs over
/// our own challenge, and holds it for [`connect`].
pub(crate) async fn probe(t: &dyn NodeTransport, typed: &str, now_ms: i64) -> Result<Probed, ConnectRefused> {
    let endpoint = typed_endpoint(typed)?;
    let addr = storage_nodes::named_key(t, &endpoint).await.map_err(ConnectRefused::Failed)?;
    let fresh = storage_nodes::fresh_status(t, &addr, true).await.map_err(ConnectRefused::Failed)?;
    let key = addr.key_bytes().ok_or(ConnectRefused::Failed(say::NOT_A_BOX.into()))?;
    note_probe(&endpoint, key, now_ms);
    let claimed = fresh.body.get("claimed").and_then(|c| c.as_bool()).unwrap_or(false);
    Ok(Probed { addr, claimed })
}

/// A setup token as hollow-blobd prints it: 64 hex characters.
fn token_shape(token: &str) -> Result<zeroize::Zeroizing<String>, ConnectRefused> {
    let t = zeroize::Zeroizing::new(token.trim().to_ascii_lowercase());
    if t.is_empty() {
        return Err(ConnectRefused::NeedsToken);
    }
    if t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ConnectRefused::BadToken);
    }
    Ok(t)
}

/// Makes the node the person compared ours: claims it with `token` while unclaimed, or
/// adopts it when it serves our roster (a new address, a reinstalled key that kept its
/// owner). A node of ours that does not count this device yet, as after a restore from the
/// phrase with every other device lost, is shown the statements that count it, once, and
/// asked again; the node judges them. Returns the node to set as our own.
pub(crate) async fn connect(
    t: &dyn NodeTransport,
    device: &NativeKeypair,
    roster: &Roster,
    typed: &str,
    node_id: &str,
    token: &str,
    now_ms: i64,
) -> Result<NodeAddr, ConnectRefused> {
    let endpoint = typed_endpoint(typed)?;
    let addr = compared(&endpoint, node_id, now_ms)?;
    // The compared key must still answer: a swap since the probe fails here.
    let fresh = storage_nodes::fresh_status(t, &addr, true).await.map_err(|why| match why.as_str() {
        say::NEW_KEY | say::UNPROVEN => ConnectRefused::KeyMoved,
        _ => ConnectRefused::Failed(why),
    })?;
    if fresh.body.get("claimed").and_then(|c| c.as_bool()).unwrap_or(false) {
        let mut serves = storage_nodes::serves_us(t, device, &roster.master, &addr).await.map_err(ConnectRefused::Failed)?;
        if serves == Serves::NotThisDevice && storage_nodes::show_device(t, device, &addr, roster).await.map_err(ConnectRefused::Failed)? {
            serves = storage_nodes::serves_us(t, device, &roster.master, &addr).await.map_err(ConnectRefused::Failed)?;
        }
        if serves != Serves::Us {
            return Err(ConnectRefused::NotOurs);
        }
    } else {
        let token = token_shape(token)?;
        storage_nodes::claim_key(t, device, &addr, &token, roster).await.map_err(ConnectRefused::Failed)?;
    }
    forget_probe(&endpoint);
    Ok(addr)
}

#[cfg(test)]
#[path = "node_connect_tests.rs"]
mod tests;
