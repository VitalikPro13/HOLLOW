//! Node-pinned cards (storage nodes, track W2): a DM file over the send limit that a newer
//! build also put on a storage node lands here as an ordinary card.
//!
//! The card lands only for the author's own verified v4 post naming the file under its pin.
//! It is pulled from its author like any file, through every byte gate. The blob ref the
//! header may carry is kept as text, never interpreted or sent, so a later build can judge it
//! without a resend.

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use zeroize::Zeroizing;

use super::file_transfer::DEFAULT_MAX_FILE_SIZE;

/// The most of a ref's JSON kept or buffered (a 0.16 ref is under 1 KiB).
pub(crate) const MAX_HELD_REF_BYTES: usize = 2048;
/// The largest file a storage node holds (0.16 `blob::MAX_SIZE`).
pub(crate) const MAX_NODE_FILE_BYTES: u64 = 1 << 40;

/// A blob ref as it arrived: JSON text this build never interprets, logs or sends. It holds
/// a file key, so its `Debug` shows only its length.
#[derive(Clone)]
pub(crate) struct HeldBlobRef(Zeroizing<String>);

impl fmt::Debug for HeldBlobRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HeldBlobRef({} bytes)", self.0.len())
    }
}

impl HeldBlobRef {
    fn json(&self) -> &str {
        self.0.as_str()
    }
}

// -- Capture --

/// The fields a 0.16 `BlobRef` names, each checked for its shape only (0.16 judges it again).
const FIELDS: [&str; 7] = ["id", "key", "nonce", "salt", "size", "scope", "nodes"];
/// Every field but `nodes` must be present.
const REQUIRED: u8 = 0b0011_1111;
const NODES: usize = 6;
const MAX_NODES: usize = 16;

fn is_lc_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The text being kept, which never grows past [`MAX_HELD_REF_BYTES`]: every piece is
/// measured before it is appended, so nothing past the cap is ever buffered.
struct Kept(Zeroizing<String>);

impl Kept {
    fn push(&mut self, piece: &str) -> bool {
        if self.0.len() + piece.len() > MAX_HELD_REF_BYTES {
            return false;
        }
        self.0.push_str(piece);
        #[cfg(test)]
        PEAK.with(|p| p.set(p.get().max(self.0.capacity())));
        true
    }

    /// `v` as a JSON string; only text that needs no escape is kept (a ref's never does).
    fn push_string(&mut self, v: &str) -> bool {
        !v.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20)
            && self.0.len() + v.len() + 2 <= MAX_HELD_REF_BYTES
            && self.push("\"")
            && self.push(v)
            && self.push("\"")
    }
}

#[cfg(test)]
thread_local! {
    /// The largest buffer a capture held, for the test that proves the cap holds while parsing.
    pub(super) static PEAK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One value of the slot, appended to the kept text when it has its field's shape and fits;
/// `field` is the known field it belongs to (`None` for one a later 0.16 may add). True when
/// it was kept.
struct ValueSeed<'a> {
    kept: &'a mut Kept,
    field: Option<usize>,
}

impl<'de> DeserializeSeed<'de> for ValueSeed<'_> {
    type Value = bool;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ValueSeed<'_> {
    type Value = bool;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a blob ref field")
    }
    fn visit_str<E>(self, v: &str) -> Result<bool, E> {
        let shaped = match self.field {
            Some(0 | 1) => is_lc_hex(v, 64),
            Some(2) => is_lc_hex(v, 16),
            Some(3) => is_lc_hex(v, 32),
            Some(5) => v == "personal",
            Some(_) => false,
            None => true,
        };
        Ok(shaped && self.kept.push_string(v))
    }
    fn visit_u64<E>(self, v: u64) -> Result<bool, E> {
        let shaped = match self.field {
            Some(4) => (1..=MAX_NODE_FILE_BYTES).contains(&v),
            Some(_) => false,
            None => true,
        };
        Ok(shaped && self.kept.push(&v.to_string()))
    }
    fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_unit<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_none<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
        let nodes = self.field == Some(NODES);
        let mut ok = (nodes || self.field.is_none()) && self.kept.push("[");
        let mut n = 0usize;
        while ok {
            let seed = ElemSeed { kept: &mut *self.kept, first: n == 0, node: nodes };
            let Some(kept) = a.next_element_seed(seed)? else { break };
            n += 1;
            ok = kept && (!nodes || n <= MAX_NODES);
        }
        if !ok {
            while a.next_element::<IgnoredAny>()?.is_some() {}
            return Ok(false);
        }
        Ok(self.kept.push("]"))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
        while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(false)
    }
}

/// One element of a string array, appended (after a comma past the first) when it fits; a
/// `node` element must be a node id.
struct ElemSeed<'a> {
    kept: &'a mut Kept,
    first: bool,
    node: bool,
}

impl<'de> DeserializeSeed<'de> for ElemSeed<'_> {
    type Value = bool;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ElemSeed<'_> {
    type Value = bool;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }
    fn visit_str<E>(self, v: &str) -> Result<bool, E> {
        Ok((!self.node || is_lc_hex(v, 32)) && (self.first || self.kept.push(",")) && self.kept.push_string(v))
    }
    fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_unit<E>(self) -> Result<bool, E> {
        Ok(false)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
        while a.next_element::<IgnoredAny>()?.is_some() {}
        Ok(false)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<bool, A::Error> {
        while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(false)
    }
}

/// One key of the slot, appended (`"key":`, after a comma past the first) when it fits.
/// `None` when it cannot be kept; else the known field it names, if any.
struct KeySeed<'a> {
    kept: &'a mut Kept,
    first: bool,
}

impl<'de> DeserializeSeed<'de> for KeySeed<'_> {
    type Value = Option<Option<usize>>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for KeySeed<'_> {
    type Value = Option<Option<usize>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a field name")
    }
    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        let kept = (self.first || self.kept.push(",")) && self.kept.push_string(v) && self.kept.push(":");
        Ok(kept.then(|| FIELDS.iter().position(|f| *f == v)))
    }
}

struct SlotVisitor;

impl<'de> Visitor<'de> for SlotVisitor {
    type Value = Option<Box<HeldBlobRef>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a blob ref")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
        let mut kept = Kept(Zeroizing::new(String::with_capacity(MAX_HELD_REF_BYTES)));
        let (mut ok, mut seen, mut first) = (kept.push("{"), 0u8, true);
        while ok {
            let Some(key) = a.next_key_seed(KeySeed { kept: &mut kept, first })? else { break };
            first = false;
            let Some(field) = key else {
                a.next_value::<IgnoredAny>()?;
                ok = false;
                break;
            };
            let bit = field.map_or(0, |i| 1u8 << i);
            ok = a.next_value_seed(ValueSeed { kept: &mut kept, field })? && seen & bit == 0;
            seen |= bit;
        }
        if !ok {
            // Past the cap or not a ref: the rest is skipped unbuffered.
            while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            return Ok(None);
        }
        Ok((seen & REQUIRED == REQUIRED && kept.push("}")).then(|| Box::new(HeldBlobRef(kept.0))))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
        while a.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

/// `deserialize_with` for a `blob` slot: any JSON value parses, so the slot never refuses its
/// carrier, and only a well-shaped ref of at most [`MAX_HELD_REF_BYTES`] is kept. The text is
/// counted as it is read: nothing past the cap is buffered, and the rest is skipped.
pub(crate) fn capture<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<HeldBlobRef>>, D::Error> {
    d.deserialize_any(SlotVisitor)
}

// -- Landing --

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

/// Whether this card is node-pinned: a DM file over the send limit with no Share (channels
/// never: phase 1 keeps blobs for DMs and Saved messages only) whose author's stored DM row
/// names it under exactly this pin. That row landed only once its v4 signature verified with
/// the pin, so the author said a storage node holds the file. The sender is not judged here:
/// `header_claim_refused` already bound the committed id's author to it, or to a device we asked.
pub(crate) fn lands(store: &crate::storage::MessageStore, local_master: &str, c: &Claim<'_>) -> bool {
    if c.sid.is_some() || c.share_backed || c.size <= DEFAULT_MAX_FILE_SIZE || c.size > MAX_NODE_FILE_BYTES {
        return false;
    }
    let (Some(mid), Some(pin), Some(author)) = (c.mid, c.pin, c.author) else { return false };
    store.dm_row_pins_file(mid, c.fid, author, local_master, pin)
}

/// Whether `identity`'s held roster counts `device` under `Roster::authority()` (0.16
/// `node_offer::counted_for`): never a removed or pending device, or the bare master.
fn counted_for(store: &crate::storage::MessageStore, identity: &str, device: &str) -> bool {
    super::roster_book::load(store, identity).is_some_and(|r| r.authority().counts(device))
}

/// The identity `device` speaks for when it hands us the file's ref, if it may: the author's
/// or our own, through a device that identity's roster counts (0.16 `blob_ref::supplier`).
fn supplier(store: &crate::storage::MessageStore, local_master: &str, device: &str, author: &str) -> Option<String> {
    let identity = super::resolver::resolve(device);
    ((identity == author || identity == local_master) && counted_for(store, &identity, device)).then_some(identity)
}

/// Whether the push fetch leaves this DM header to the app: it could be a node-pinned card
/// (over the send limit, a pin, no Share, no inline bytes), which only the live arm lands.
pub(crate) fn for_the_app(h: &super::types::FileHeaderPayload) -> bool {
    h.sid.is_none()
        && h.share_ref.is_none()
        && h.inline_bytes.is_none()
        && h.blob_pin.is_some()
        && h.size > DEFAULT_MAX_FILE_SIZE
        && h.size <= MAX_NODE_FILE_BYTES
}

/// Mark the card just written for the claim's file node-pinned (`lands` said so) and keep
/// the ref it carried when its sender may supply one: into an empty slot, or over a ref from
/// anyone but the author's counted device when the author's counted device sends it. The
/// write re-checks the pinned post itself. False when no card was marked.
pub(crate) fn land(store: &crate::storage::MessageStore, local_master: &str, c: &Claim<'_>, held: Option<&HeldBlobRef>) -> bool {
    let (Some(mid), Some(pin), Some(author)) = (c.mid, c.pin, c.author) else { return false };
    let held = held.and_then(|r| {
        let who = supplier(store, local_master, c.sender, author)?;
        let over = match store.held_blob_supplier(c.fid) {
            None => None,
            Some(prev) if who == author && !counted_for(store, author, &prev) => Some(prev),
            Some(_) => return None,
        };
        Some((r, over))
    });
    let write = crate::storage::messages::NodeCardWrite {
        fid: c.fid,
        mid,
        author,
        local_master,
        pin,
        limit: DEFAULT_MAX_FILE_SIZE,
        held: held.as_ref().map(|(r, over)| crate::storage::messages::HeldRefWrite { json: r.json(), from: c.sender, over: over.as_deref() }),
    };
    let pinned = matches!(store.pin_node_card(&write), Ok(true));
    if pinned {
        let fid = c.fid;
        hollow_log!("[HOLLOW-FILE] {fid} is node-pinned: a newer build also keeps it on a storage node");
    }
    pinned
}

/// A synced DM card whose item verified as `author`'s: it is node-pinned by the same rule as
/// a header, once the row and the card are written.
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
