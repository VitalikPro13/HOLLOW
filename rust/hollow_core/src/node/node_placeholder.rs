//! Node-only placeholder cards (storage nodes, track W2): a DM file a newer build put on
//! a storage node lands here as a card this build shows and never fills.
//!
//! The card lands only for the author's own verified v4 post naming the file under its
//! pin, and takes no bytes on any path. The blob ref the header may carry is kept as text,
//! never read or sent, so a later build can judge it without a resend.

use serde::{Deserialize, Deserializer};
use zeroize::Zeroizing;

use super::file_transfer::DEFAULT_MAX_FILE_SIZE;

/// The most of a ref's JSON kept (a 0.16 ref is under 1 KiB).
pub(crate) const MAX_HELD_REF_BYTES: usize = 2048;
/// The largest file a storage node holds (0.16 `blob::MAX_SIZE`).
pub(crate) const MAX_NODE_FILE_BYTES: u64 = 1 << 40;

/// A blob ref as it arrived: JSON text this build never reads, logs or sends. It holds a
/// file key, so its `Debug` shows only its length.
#[derive(Clone)]
pub(crate) struct HeldBlobRef(Zeroizing<String>);

impl std::fmt::Debug for HeldBlobRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HeldBlobRef({} bytes)", self.0.len())
    }
}

impl HeldBlobRef {
    fn json(&self) -> &str {
        self.0.as_str()
    }
}

/// `deserialize_with` for a `blob` slot: any JSON value parses, and only an object of at
/// most [`MAX_HELD_REF_BYTES`] is kept, so the slot never refuses its carrier.
pub(crate) fn capture<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<HeldBlobRef>>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    if !value.is_object() {
        return Ok(None);
    }
    let text = Zeroizing::new(serde_json::to_string(&value).unwrap_or_default());
    Ok((text.len() <= MAX_HELD_REF_BYTES).then(|| Box::new(HeldBlobRef(text))))
}

/// What a DM FileHeader or a synced card claims about its file.
pub(crate) struct Claim<'a> {
    pub fid: &'a str,
    pub mid: Option<&'a str>,
    pub sid: Option<&'a str>,
    pub size: u64,
    pub share_backed: bool,
    pub pin: Option<&'a str>,
    /// The author master the committed file id names.
    pub author: Option<&'a str>,
    /// The device that delivered it.
    pub sender: &'a str,
}

/// Whether this card lands as a node-only placeholder: a DM file over the send limit with
/// no Share (channels never: phase 1 keeps blobs for DMs and Saved messages only) whose
/// author's stored DM row names it under exactly this pin. That row landed only once its v4
/// signature verified with the pin, so the author said the file rides a storage node.
pub(crate) fn lands(store: &crate::storage::MessageStore, local_master: &str, c: &Claim<'_>) -> bool {
    if c.sid.is_some() || c.share_backed || c.size <= DEFAULT_MAX_FILE_SIZE || c.size > MAX_NODE_FILE_BYTES {
        return false;
    }
    let (Some(mid), Some(pin), Some(author)) = (c.mid, c.pin, c.author) else { return false };
    store.dm_row_pins_file(mid, c.fid, author, local_master, pin)
}

/// Whether `sender` may hand us the file's blob ref: a device speaking for its author or for
/// our own identity (0.16 `blob_ref::may_supply`).
fn may_supply(c: &Claim<'_>, local_master: &str) -> bool {
    let speaker = super::resolver::resolve(c.sender);
    c.author.is_some_and(|a| speaker == a) || speaker == local_master
}

/// Whether the push fetch leaves this DM header to the app: it could be a node-only card
/// (over the send limit, a pin, no Share, no inline bytes), which only the live arm lands.
pub(crate) fn for_the_app(h: &super::types::FileHeaderPayload) -> bool {
    h.sid.is_none()
        && h.share_ref.is_none()
        && h.inline_bytes.is_none()
        && h.blob_pin.is_some()
        && h.size > DEFAULT_MAX_FILE_SIZE
        && h.size <= MAX_NODE_FILE_BYTES
}

/// Make the card just written for the claim's file a placeholder (`lands` said so), keeping
/// the ref it carried when its sender may supply one. False when the card is not a node-only
/// one after all.
pub(crate) fn land(store: &crate::storage::MessageStore, local_master: &str, c: &Claim<'_>, held: Option<&HeldBlobRef>) -> bool {
    let fid = c.fid;
    if !matches!(store.mark_file_node_only(fid, DEFAULT_MAX_FILE_SIZE), Ok(true)) {
        return false;
    }
    if let Some(r) = held.filter(|_| may_supply(c, local_master)) {
        let _ = store.hold_blob_ref(fid, r.json(), c.sender);
    }
    hollow_log!("[HOLLOW-FILE] {fid} is node-only: its card shows, this build takes no bytes for it");
    true
}

/// A synced DM card whose item verified as `author`'s: it becomes a placeholder by the
/// same rule as a header, once the row and the card are written.
pub(crate) fn land_synced(
    store: &crate::storage::MessageStore,
    local_master: &str,
    sync_sender: &str,
    card: &super::types::SyncFileMetaItem,
    mid: &str,
    author: &str,
    pin: Option<&str>,
) -> bool {
    let claim = Claim {
        fid: &card.fid, mid: Some(mid), sid: None, size: card.size, share_backed: false,
        pin, author: Some(author), sender: sync_sender,
    };
    lands(store, local_master, &claim) && land(store, local_master, &claim, card.held_ref.as_deref())
}

#[cfg(test)]
#[path = "node_placeholder_tests.rs"]
mod tests;
