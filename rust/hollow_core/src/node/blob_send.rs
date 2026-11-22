//! The send side of storage-node blobs (phase 1, track S5): when a DM file post is sealed into a
//! blob and signed v4, which devices its ref reaches, and the placement seam S4/S7 fill.
//!
//! A post signs v4 only while the relay this device is logged in to says it keeps builds older
//! than 0.15 out: one signature reaches every device of the conversation, and a 0.14 device drops
//! a v4 post whole.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use super::blob::{self, BlobId, BlobIndex, BlobKey, NoncePrefix, SealedBlob};
use super::blob_ref::{BlobRef, SCOPE_PERSONAL};
use super::node_offer::NodeAddr;

/// The first minor version every peer must run before a post may sign v4 (W1 verifies it).
pub(crate) const V4_FLOOR: u64 = 15;

fn floors() -> &'static Mutex<HashMap<String, u64>> {
    static F: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

/// What the relay `device` is logged in to stated on this session: the oldest build it lets in
/// (`floor`, a 0.x minor), or `None` (an older relay, `OLD_CLIENTS=admit`, or no session).
/// Called on every login and resume, and with `None` whenever the session ends. Only the main
/// node's own session writes it: the push fetch logs in as the SAME device, so a call from the
/// shared login (`ws_client::connect_and_auth`) or the fetch would flip the main node's switch
/// (source guard `s5_only_the_main_nodes_session_writes_the_relay_floor`).
#[allow(dead_code)] // the relay half (A9) calls it from ws_client
pub(crate) fn note_relay_floor(device: &str, floor: Option<u64>) {
    let mut f = floors().lock().unwrap_or_else(|e| e.into_inner());
    match floor {
        Some(v) => f.insert(device.to_owned(), v),
        None => f.remove(device),
    };
}

/// Whether a new post of `device` may sign v4: false until its relay says it keeps pre-0.15
/// builds out (fail closed).
pub(crate) fn sends_allowed(device: &str) -> bool {
    floors().lock().unwrap_or_else(|e| e.into_inner()).get(device).is_some_and(|f| *f >= V4_FLOOR)
}

/// The node a DM file post is sealed for, `None` when the post stays v2/v3: a DM (Saved
/// messages too), our own node configured by a counted device, a whole file in hand (not
/// Share-backed) of 1 byte to the blob cap, and the relay floor.
pub(crate) fn wants_blob(
    store: &crate::storage::MessageStore,
    local_master: &str,
    device: &str,
    dm: bool,
    share_backed: bool,
    size: u64,
) -> Option<NodeAddr> {
    if !dm || share_backed || size == 0 || size > blob::MAX_SIZE || !sends_allowed(device) {
        return None;
    }
    let node = super::node_offer::own_node(store, local_master)?;
    node.node_id().is_some().then_some(node)
}

/// A sealed post's blob and the salt its pin hides the id under.
pub(crate) struct SealedSend {
    pub sealed: SealedBlob,
    pub salt: [u8; 16],
}

/// The plaintext hash a file id is built from, and the blob when `want`: both from ONE pass over
/// `data` (S1 F1: the id names exactly the bytes sealed). The one production source of a v4 pin.
/// A seal failure sends the post without a blob.
pub(crate) fn seal_for_send(data: &[u8], want: bool) -> (String, Option<SealedSend>) {
    if want {
        let mut salt = [0u8; 16];
        if getrandom::fill(&mut salt).is_ok()
            && let Ok(sealed) = blob::encrypt(data, data.len() as u64, |_, _| Ok(()))
        {
            return (hex::encode(sealed.plain_sha256), Some(SealedSend { sealed, salt }));
        }
        hollow_log!("[HOLLOW-FILE] Sealing a blob failed; the post goes without one");
    }
    (super::file_commit::sha256_hex(data), None)
}

/// The ref of a sealed post, shaped as receivers require (`None` if it is not).
pub(crate) fn blob_ref_for(s: &SealedSend, node: &NodeAddr) -> Option<BlobRef> {
    let r = BlobRef {
        id: s.sealed.id.hex(),
        key: s.sealed.key.hex(),
        nonce: s.sealed.prefix.hex(),
        salt: hex::encode(s.salt),
        size: s.sealed.size,
        scope: SCOPE_PERSONAL.to_owned(),
        nodes: node.node_id().into_iter().collect(),
    };
    r.refused().is_none().then_some(r)
}

/// The devices of a DM fan-out that get the ref: our own counted siblings, and the counted
/// devices of the recipient when we grant them our node. Everyone else gets the v4 post alone
/// (the pin hides the blob). Never a bare master id.
pub(crate) fn ref_targets<'a>(
    store: &crate::storage::MessageStore,
    local_master: &str,
    recipient_master: &str,
    targets: impl IntoIterator<Item = &'a String>,
) -> std::collections::HashSet<String> {
    let granted = super::node_offer::grantees(store, local_master).contains(recipient_master);
    let mut out = std::collections::HashSet::new();
    for t in targets {
        let identity = super::resolver::resolve(t);
        let may = identity == local_master || (identity == recipient_master && granted);
        if may && !super::node_offer::endpoint_audience(store, &identity, [t.clone()]).is_empty() {
            out.insert(t.clone());
        }
    }
    out
}

// -- Placement seam --

/// One blob to put on our node, handed over once the post's DM row is written (so it binds).
/// The placer re-seals `source` (our at-rest plaintext) through `BlobOpener::reseal`, so it can
/// only upload the pinned ciphertext, and it re-checks `blob_ref::bound_blob` before its first
/// byte and before it records `placed` (a post hidden meanwhile is never uploaded).
#[allow(dead_code)] // read by the placer S4/S7 register
pub(crate) struct PlaceJob {
    pub fid: String,
    pub node: NodeAddr,
    pub id: BlobId,
    pub index: BlobIndex,
    pub key: BlobKey,
    pub prefix: NoncePrefix,
    pub size: u64,
    pub source: std::path::PathBuf,
    pub local_master: String,
    pub device: String,
    pub db_path: String,
    pub db_passphrase: String,
}

impl std::fmt::Debug for PlaceJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaceJob").field("fid", &self.fid).field("size", &self.size).finish_non_exhaustive()
    }
}

pub(crate) type PlaceFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// What uploads a blob (S4's client, S7's retries). Registered per device, so nodes sharing one
/// process (the harness) never cross identities.
pub(crate) trait BlobPlacer: Send + Sync {
    fn place(&self, job: PlaceJob) -> PlaceFuture;
}

fn placers() -> &'static Mutex<HashMap<String, Arc<dyn BlobPlacer>>> {
    static P: OnceLock<Mutex<HashMap<String, Arc<dyn BlobPlacer>>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

#[allow(dead_code)] // set by S4/S7 at node start
pub(crate) fn set_placer(device: &str, p: Option<Arc<dyn BlobPlacer>>) {
    let mut m = placers().lock().unwrap_or_else(|e| e.into_inner());
    match p {
        Some(p) => m.insert(device.to_owned(), p),
        None => m.remove(device),
    };
}

/// Hand a job to this device's placer, if one is set; the durable row was written with the ref,
/// before the DM row. The post never waits for it.
pub(crate) fn enqueue(job: PlaceJob) {
    let placer = placers().lock().unwrap_or_else(|e| e.into_inner()).get(&job.device).cloned();
    if let Some(p) = placer {
        tokio::spawn(p.place(job));
    }
}

#[cfg(test)]
#[path = "blob_send_tests.rs"]
mod tests;
