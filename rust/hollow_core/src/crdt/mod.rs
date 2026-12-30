pub(crate) mod admin_lww;
pub(crate) mod anchor;
pub(crate) mod authority;
pub(crate) mod digest;
pub(crate) mod dominance;
pub(crate) mod fold;
pub(crate) mod hold;
pub(crate) mod hlc;
pub(crate) mod limits;
pub(crate) mod lock_state;
pub(crate) mod members;
pub(crate) mod operations;
pub(crate) mod owner_mark;
pub(crate) mod record;
pub(crate) mod refold;
pub(crate) mod refold_write;
pub(crate) mod server_state;
pub(crate) mod settle;
#[cfg(test)]
mod settle_again_tests;
pub(crate) mod sync;
pub(crate) mod verdict;
pub(crate) mod voids;

use std::sync::OnceLock;

/// Device→master resolver hook: `ServerState` is keyed by MASTER identity while
/// lookups arrive with DEVICE peer_ids, and a hook keeps `crdt` free of a
/// `node::resolver` dependency. Default is passthrough, so unit tests stay pure.
type ResolverFn = fn(&str) -> String;

static IDENTITY_RESOLVER: OnceLock<ResolverFn> = OnceLock::new();

/// Install the device→master resolver at node startup; only the first call wins.
pub(crate) fn set_identity_resolver(f: ResolverFn) {
    let _ = IDENTITY_RESOLVER.set(f);
}

/// Resolve a peer_id to its master identity, unchanged if no resolver is installed.
pub(crate) fn resolve_identity(peer_id: &str) -> String {
    match IDENTITY_RESOLVER.get() {
        Some(f) => f(peer_id),
        None => peer_id.to_string(),
    }
}

/// Deterministic keys for the CRDT unit tests: a signature binds an op to an
/// author whose peer_id is DERIVED from the key, so a made-up author string
/// like "alice" can never survive `ingest_remote`.
#[cfg(test)]
pub(crate) mod testkeys {
    use crate::identity::native_identity::NativeKeypair;
    use base64::Engine as _;

    /// `(keypair, peer_id, pk_b64)` for a small tag. Same tag = same identity.
    pub(crate) fn keys(tag: u8) -> (NativeKeypair, String, String) {
        let kp = NativeKeypair::from_secret_bytes(&[tag.wrapping_add(1); 32]);
        let pk = base64::engine::general_purpose::STANDARD.encode(kp.public_key_protobuf());
        let id = kp.peer_id();
        (kp, id, pk)
    }

    /// `keys` for more identities than a tag holds.
    pub(crate) fn keys_n(n: u32) -> (NativeKeypair, String, String) {
        let mut secret = [7u8; 32];
        secret[..4].copy_from_slice(&n.to_be_bytes());
        let kp = NativeKeypair::from_secret_bytes(&secret);
        let pk = base64::engine::general_purpose::STANDARD.encode(kp.public_key_protobuf());
        let id = kp.peer_id();
        (kp, id, pk)
    }

    /// A server owned by `tag`, wired with HLC and signer so it can author signed ops.
    pub(crate) fn owned_state(
        server_id: &str,
        name: &str,
        tag: u8,
    ) -> (super::server_state::ServerState, String) {
        let (kp, id, pk) = keys(tag);
        let mut state =
            super::server_state::ServerState::new(server_id.into(), name.into(), id.clone());
        state.set_signer(kp, pk);
        (state, id)
    }
}

/// Custom emote name rules: 2-24 chars of `[a-z0-9_]` (lowercase enforced at
/// authoring; validated again at every ingest so a hostile client can't
/// smuggle markup/whitespace into message tokens through the emote registry).
pub(crate) fn valid_emote_name(name: &str) -> bool {
    (2..=24).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Channel id rules: 1-64 bytes of `[A-Za-z0-9_-]`, checked at every ingest. An id
/// names relay ring topics (`{owner}.{id}` must fit the relay's 128 bytes) and MLS
/// subgroups (`{server}#{id}`), so `~`, `.`, `#` and `:` never appear in one.
pub(crate) fn valid_channel_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A peer id as the relay's `is_peer_id_shape` reads one: 40 to 64 base58 characters.
pub(crate) fn peer_id_shape(id: &str) -> bool {
    (40..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'))
}

/// Emote hashes are full SHA-256 hex (content addressing IS the integrity
/// check — receivers verify bytes against this before caching).
pub(crate) fn valid_emote_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
