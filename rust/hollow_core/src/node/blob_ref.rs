//! A storage-node blob on the wire (`BlobRef`, storage nodes phase 1, track S5): its lenient
//! parse, its shape, and the one way a received ref is kept or served.
//!
//! A ref is a claim, never authority: it binds only to the row the author's v4 signature pins
//! (the file's committed mid, the id's author, `blob_pin(salt, id, size)`), and that binding is
//! judged again at every read ([`bound_blob`]). Anything that does not bind is STRIPPED and the
//! header, card or item that carried it goes on as if it had none.

use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeStruct, Serializer};
use zeroize::Zeroizing;

use super::blob;

/// At most this many node ids in a ref's hint.
pub(crate) const MAX_NODES: usize = 16;
/// The only scope phase 1 keeps; any other strips (a later build may add one).
pub(crate) const SCOPE_PERSONAL: &str = "personal";

/// The key-carrying reference to one sealed blob. Rides only inside Olm (DM file headers and DM
/// sync cards); never on a Relay-lane type.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BlobRef {
    pub id: String,
    pub key: Zeroizing<String>,
    pub nonce: String,
    pub salt: String,
    pub size: u64,
    pub scope: String,
    /// Node ids the sender placed it on: a hint resolved only through the offer registry.
    pub nodes: Vec<String>,
}

impl std::fmt::Debug for BlobRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobRef").field("size", &self.size).field("scope", &self.scope).finish_non_exhaustive()
    }
}

impl serde::Serialize for BlobRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut st = s.serialize_struct("BlobRef", 7)?;
        st.serialize_field("id", &self.id)?;
        st.serialize_field("key", self.key.as_str())?;
        st.serialize_field("nonce", &self.nonce)?;
        st.serialize_field("salt", &self.salt)?;
        st.serialize_field("size", &self.size)?;
        st.serialize_field("scope", &self.scope)?;
        st.serialize_field("nodes", &self.nodes)?;
        st.end()
    }
}

fn is_lc_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl BlobRef {
    /// Why this ref may not be used, `None` when its every field has its shape. Signer and
    /// receiver both ask it (shape checks at both ends).
    pub(crate) fn refused(&self) -> Option<&'static str> {
        if blob::BlobId::parse(&self.id).is_err() {
            return Some("the blob id is not 64 lowercase hex");
        }
        if !is_lc_hex(&self.key, 64) {
            return Some("the key is not 64 lowercase hex");
        }
        if blob::NoncePrefix::parse(&self.nonce).is_err() {
            return Some("the nonce prefix is not 16 lowercase hex");
        }
        if blob::parse_salt(&self.salt).is_err() {
            return Some("the salt is not 32 lowercase hex");
        }
        if self.size == 0 || self.size > blob::MAX_SIZE {
            return Some("the size is out of range");
        }
        if self.scope != SCOPE_PERSONAL {
            return Some("a scope this build does not keep");
        }
        if self.nodes.len() > MAX_NODES || !self.nodes.iter().all(|n| is_lc_hex(n, 32)) {
            return Some("the node hint is not up to 16 node ids");
        }
        None
    }

    /// The commitment a v4 message signs for this blob, `None` for an ill-shaped ref.
    pub(crate) fn pin(&self) -> Option<String> {
        let salt = blob::parse_salt(&self.salt).ok()?;
        let id = blob::BlobId::parse(&self.id).ok()?;
        Some(blob::pin(&salt, &id, self.size))
    }
}

// -- Lenient parse --

/// One value inside the slot, of whatever JSON kind arrived.
enum Loose {
    Str(String),
    Num(u64),
    Strs(Vec<String>),
    Other,
}

impl<'de> serde::Deserialize<'de> for Loose {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Loose;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E>(self, v: &str) -> Result<Loose, E> {
                Ok(Loose::Str(v.to_owned()))
            }
            fn visit_string<E>(self, v: String) -> Result<Loose, E> {
                Ok(Loose::Str(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Loose, E> {
                Ok(Loose::Num(v))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Loose, E> {
                Ok(Loose::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Loose, E> {
                Ok(Loose::Other)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Loose, E> {
                Ok(Loose::Other)
            }
            fn visit_unit<E>(self) -> Result<Loose, E> {
                Ok(Loose::Other)
            }
            fn visit_none<E>(self) -> Result<Loose, E> {
                Ok(Loose::Other)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Loose, A::Error> {
                let mut out = Vec::new();
                let mut bad = false;
                while let Some(item) = a.next_element::<Loose>()? {
                    match item {
                        Loose::Str(s) if out.len() <= MAX_NODES => out.push(s),
                        _ => bad = true,
                    }
                }
                Ok(if bad { Loose::Other } else { Loose::Strs(out) })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Loose, A::Error> {
                while a.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Loose::Other)
            }
        }
        d.deserialize_any(V)
    }
}

/// `deserialize_with` for every `blob` slot: any JSON value parses, and anything but a
/// well-shaped ref reads as none, so a bad ref never refuses its carrier (W1 review M3).
/// Residual (rev 2 F9): a number past f64 range or nesting past serde_json's depth limit fails
/// the carrier, as it does in any other field; only the frame's own builder can write one.
pub(crate) fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<BlobRef>>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<Box<BlobRef>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a blob ref")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            let (mut id, mut key, mut nonce, mut salt, mut size, mut scope, mut nodes) =
                (None, None, None, None, None, None, None);
            let mut bad = false;
            while let Some(name) = a.next_key::<Loose>()? {
                let value = a.next_value::<Loose>()?;
                let Loose::Str(name) = name else { bad = true; continue };
                match (name.as_str(), value) {
                    ("id", Loose::Str(v)) => id = Some(v),
                    ("key", Loose::Str(v)) => key = Some(Zeroizing::new(v)),
                    ("nonce", Loose::Str(v)) => nonce = Some(v),
                    ("salt", Loose::Str(v)) => salt = Some(v),
                    ("size", Loose::Num(v)) => size = Some(v),
                    ("scope", Loose::Str(v)) => scope = Some(v),
                    ("nodes", Loose::Strs(v)) => nodes = Some(v),
                    ("id" | "key" | "nonce" | "salt" | "size" | "scope" | "nodes", _) => bad = true,
                    _ => {}
                }
            }
            let (Some(id), Some(key), Some(nonce), Some(salt), Some(size), Some(scope)) = (id, key, nonce, salt, size, scope) else {
                return Ok(stripped("a field is missing"));
            };
            if bad {
                return Ok(stripped("a field has the wrong type"));
            }
            let r = BlobRef { id, key, nonce, salt, size, scope, nodes: nodes.unwrap_or_default() };
            match r.refused() {
                Some(why) => Ok(stripped(why)),
                None => Ok(Some(Box::new(r))),
            }
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
            while a.next_element::<IgnoredAny>()?.is_some() {}
            Ok(stripped("not an object"))
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(stripped("not an object"))
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(stripped("not an object"))
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(stripped("not an object"))
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(stripped("not an object"))
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(stripped("not an object"))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

fn stripped(why: &str) -> Option<Box<BlobRef>> {
    hollow_log!("[HOLLOW-SECURITY] STRIPPED a blob ref on parse: {why}");
    None
}

// -- Receive side --

/// Whether a FileHeader's ref asks for the node-only size rule: a well-shaped personal ref of
/// the header's own size on a DM header (a channel header never carries one in phase 1).
pub(crate) fn node_backed(blob: &Option<Box<BlobRef>>, sid: Option<&str>, size: u64) -> bool {
    sid.is_none() && blob.as_deref().is_some_and(|b| b.refused().is_none() && b.size == size)
}

/// Whether `fid`'s card is node-only, so only a node fetch may fill it: a DM card over the send
/// limit that landed because a ref named it (recorded where it landed, never inferred from
/// the size).
pub(crate) fn node_only(store: &crate::storage::MessageStore, fid: &str) -> bool {
    store.file_node_only(fid, super::file_transfer::DEFAULT_MAX_FILE_SIZE)
}

fn mark_node_only(store: &crate::storage::MessageStore, fid: &str) {
    if let Ok(true) = store.mark_file_node_only(fid, super::file_transfer::DEFAULT_MAX_FILE_SIZE) {
        hollow_log!("[HOLLOW-FILE] {fid} is node-only: its bytes come only from a storage node");
    }
}

/// Which carrier brought a ref: a header's card over the send limit landed BECAUSE of its ref
/// (the size gate's exemption), a synced card landed whatever it carried, a held one is a
/// 0.15 copy judged as a synced card's and bound, marked and erased in one write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Carrier {
    Header,
    Synced,
    Held,
}

/// The identity a sender device speaks for when it supplies a ref, if it may supply one at all:
/// the file's author or our own identity, through a device that identity's held roster counts
/// (never a removed device, one that only waited, or the bare master).
fn supplier(store: &crate::storage::MessageStore, local_master: &str, device: &str, author: &str) -> Option<String> {
    let identity = super::resolver::resolve(device);
    let may = may_supply(&identity, author, local_master) && super::node_offer::counted_for(store, &identity, device);
    may.then_some(identity)
}

/// Whose devices may hand us a file's ref at all: its author's or our own.
fn may_supply(identity: &str, author: &str, local_master: &str) -> bool {
    identity == author || identity == local_master
}

/// Keep the ref a DM FileHeader carried, once its card is written. Strips (logs, keeps nothing)
/// on every failure; never refuses the header.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ingest_header(
    store: &crate::storage::MessageStore,
    local_master: &str,
    sender_device: &str,
    fid: &str,
    sid: Option<&str>,
    size: u64,
    blob: &Option<Box<BlobRef>>,
    meta_written: bool,
) {
    let Some(r) = blob.as_deref() else { return };
    if let Some(why) = ingest_refused(store, local_master, sender_device, fid, sid.is_some(), size, r, meta_written, Carrier::Header) {
        hollow_log!("[HOLLOW-SECURITY] STRIPPED blob ref for {fid}: {why}");
    }
}

/// Keep the ref a DM sync card carried, once the card landed (`synced_file_meta` passed).
pub(crate) fn ingest_synced(
    store: &crate::storage::MessageStore,
    local_master: &str,
    sender_device: &str,
    card: &super::types::SyncFileMetaItem,
) {
    let Some(r) = card.blob.as_deref() else { return };
    if let Some(why) = ingest_refused(store, local_master, sender_device, &card.fid, false, card.size, r, true, Carrier::Synced) {
        let fid = &card.fid;
        hollow_log!("[HOLLOW-SECURITY] STRIPPED blob ref for {fid}: {why}");
    }
}

#[allow(clippy::too_many_arguments)]
fn ingest_refused(
    store: &crate::storage::MessageStore,
    local_master: &str,
    sender_device: &str,
    fid: &str,
    channel: bool,
    size: u64,
    r: &BlobRef,
    landed: bool,
    carrier: Carrier,
) -> Option<&'static str> {
    if let Some(why) = r.refused() {
        return Some(why);
    }
    if channel {
        return Some("phase 1 keeps blobs only on DM carriers");
    }
    if !super::file_commit::is_committed_id(fid) {
        return Some("the file id commits to nothing");
    }
    if !landed {
        return Some("its card did not land");
    }
    if r.size != size {
        return Some("its size is not the committed size");
    }
    let Some(row) = store.get_file_metadata(fid).ok().flatten() else { return Some("no card holds it") };
    let author = super::resolver::resolve(&row.sender_id);
    let Some(mid) = row.message_id.clone() else { return Some("the card names no message") };
    if row.context_type != "dm" || row.size_bytes != r.size {
        return Some("the card is not this DM file");
    }
    let Some(identity) = supplier(store, local_master, sender_device, &author) else {
        return Some("only the author's or our own counted devices supply one");
    };
    // The header's card is here only by the ref (or was the author's to restate), so it stays
    // node-only even if the ref does not bind; a synced card only once its ref binds.
    if carrier == Carrier::Header {
        mark_node_only(store, fid);
    }
    let (Some(json), Some(pin)) = (ref_json(r), r.pin()) else { return Some("unwritable") };
    let bind = crate::storage::messages::BlobBind {
        fid, json: &json, size: r.size, mid: &mid, author: &row.sender_id,
        pin: &pin, local_master, from_author: identity == author,
    };
    let bound = match carrier {
        Carrier::Held => store.bind_held_blob_ref(&bind, super::file_transfer::DEFAULT_MAX_FILE_SIZE),
        Carrier::Header | Carrier::Synced => store.set_file_blob(&bind),
    };
    match bound {
        Ok(true) => {
            if carrier == Carrier::Synced {
                mark_node_only(store, fid);
            }
            None
        }
        Ok(false) => Some("it binds to no row the author signed, or one is held"),
        Err(_) => Some(STORE_REFUSED),
    }
}

/// Why [`ingest_refused`] failed when the fault was the store's, not the ref's.
const STORE_REFUSED: &str = "the store refused it";

/// `r` as JSON in a buffer sized to it before the first byte is written and wiped when
/// dropped: it carries the file's key.
pub(crate) fn ref_json(r: &BlobRef) -> Option<Zeroizing<String>> {
    let mut bytes = crate::crypto::wiped::sized_json(r).ok()?;
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(json) => Some(Zeroizing::new(json)),
        Err(e) => {
            drop(Zeroizing::new(e.into_bytes()));
            None
        }
    }
}

/// What [`ingest_held_refs`] did with the refs 0.15 kept: bound, or dropped.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct HeldOutcome {
    pub bound: usize,
    pub dropped: usize,
}

/// The refs 0.15 (W2) kept opaque on node-pinned DM cards, judged ONCE through the rules a
/// DM sync card's ref meets live (shape and personal scope, the committed file id and size, a
/// supplier the author's or our own roster counts now, the author's own v4 row pinning it),
/// so 0.15's node-pinned mark grants nothing. A ref that fails is dropped, never kept for a
/// later try; every held ref is erased once judged. Run after the resolver and our roster warm.
pub(crate) fn ingest_held_refs(store: &crate::storage::MessageStore, local_master: &str) -> HeldOutcome {
    let mut out = HeldOutcome::default();
    for (fid, json, from) in store.held_blob_refs() {
        match held_ref_refused(store, local_master, &fid, &json, &from) {
            // Its bind erased the held copy in the same write.
            None => out.bound += 1,
            Some(STORE_REFUSED) => {
                hollow_log!("[HOLLOW-STORAGE] A held 0.15 blob ref for {fid} was not judged; judged again at the next start");
            }
            Some(why) => {
                out.dropped += 1;
                hollow_log!("[HOLLOW-SECURITY] DROPPED a held 0.15 blob ref for {fid}: {why}");
                if store.clear_held_blob_ref(&fid).is_err() {
                    hollow_log!("[HOLLOW-STORAGE] A held 0.15 blob ref for {fid} was not erased; judged again at the next start");
                }
            }
        }
    }
    out
}

fn held_ref_refused(
    store: &crate::storage::MessageStore,
    local_master: &str,
    fid: &str,
    json: &str,
    from: &str,
) -> Option<&'static str> {
    let mut de = serde_json::Deserializer::from_str(json);
    let Ok(Some(r)) = lenient(&mut de) else { return Some("not a well-shaped ref") };
    if de.end().is_err() {
        return Some("not a well-shaped ref");
    }
    let Some(row) = store.get_file_metadata(fid).ok().flatten() else { return Some("no card holds it") };
    ingest_refused(store, local_master, from, fid, row.context_type != "dm", row.size_bytes, &r, true, Carrier::Held)
}

/// The ref we hold for `fid`, only while it still binds: shaped, not dead, the file not
/// expired, its size the card's, and the author's own v4 row for the card's mid (not hidden)
/// pinning exactly this ref. The ONE reader of `files.blob_json`.
pub(crate) fn bound_blob(store: &crate::storage::MessageStore, local_master: &str, fid: &str) -> Option<BlobRef> {
    let c = store.blob_candidate(fid)?;
    let r: BlobRef = {
        let mut de = serde_json::Deserializer::from_str(&c.json);
        *lenient(&mut de).ok()??
    };
    let pin = r.pin()?;
    (r.size == c.size && store.dm_row_pins(&c.mid, &c.author, local_master, &pin)).then_some(r)
}

/// Drop `fid`'s ref for good: it failed as the author's fault (S1 `Fault::Ref`) or its bytes
/// did not hash to the file id. A dead file never binds or serves a ref again.
#[allow(dead_code)] // called by S6's fetch ladder
pub(crate) fn strip_blob(store: &crate::storage::MessageStore, fid: &str, why: &str) {
    hollow_log!("[HOLLOW-SECURITY] STRIPPED blob ref for {fid} for good: {why}");
    let _ = store.kill_file_blob(fid);
}

// -- Serve side --

/// The ref a DM sync item may carry to `target_device`, `None` unless every rule holds: the card
/// is the row's own DM file (its mid, its author), the ref still binds, and the target is a
/// counted device of ours, or (when we are the author) a device of the DM partner that the live
/// send would hand the ref to (`blob_send::ref_targets`: our node is offered to them and
/// taken). The same rule a receiver applies to the supplier.
pub(crate) fn serve_for(
    store: &crate::storage::MessageStore,
    local_master: &str,
    file: &crate::storage::StoredFile,
    msg: &crate::storage::messages::StoredMessage,
    target_device: &str,
) -> Option<Box<BlobRef>> {
    let mid = msg.message_id.as_deref()?;
    let author = if msg.is_mine { local_master.to_string() } else { msg.peer_id.clone() };
    let card_is_the_rows = file.context_type == "dm"
        && file.message_id.as_deref() == Some(mid)
        && super::resolver::resolve(&file.sender_id) == author;
    if !card_is_the_rows {
        return None;
    }
    let target = super::resolver::resolve(target_device);
    // Our own devices may hold any of our refs; the partner only one of the row's conversation.
    // The card's own conversation is not compared: the mid already ties it to this row, and a
    // sibling echo's card is filed under our own id.
    let audience_ok = if target == local_master {
        true
    } else {
        // Catch-up never hands out what the live send withheld (R-SN-27).
        let device = target_device.to_string();
        author == local_master
            && target == msg.peer_id
            && super::blob_send::ref_targets(store, local_master, &msg.peer_id, [&device]).contains(&device)
    };
    if !audience_ok || super::node_offer::endpoint_audience(store, &target, [target_device.to_string()]).is_empty() {
        return None;
    }
    bound_blob(store, local_master, &file.file_id).map(Box::new)
}

#[cfg(test)]
#[path = "blob_ref_tests.rs"]
pub(crate) mod tests;
