//! What the node knows of the blob format (track S1, `node/blob.rs` in hollow_core):
//! geometry and hashes only. The node never sees a key; it checks that an index
//! hashes to its id and that every ciphertext chunk hashes to its index entry.
//!
//! Index object = commit(32) || h_0(32) || .. || h_{n-1}(32); entry 0 is the
//! sender's key commitment and is opaque here. id = SHA-256(index).

use sha2::{Digest, Sha256};

pub const CHUNK_PLAIN: u64 = 1024 * 1024;
pub const TAG: u64 = 16;
pub const CHUNK_CT: u64 = CHUNK_PLAIN + TAG;
pub const MAX_CHUNKS: u64 = 1 << 20;
pub const HASH: usize = 32;

/// A blob id: 64 lowercase hex characters, nothing else.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlobId(pub [u8; 32]);

impl BlobId {
    /// Strict parse: exactly 64 lowercase hex digits. Ids name files, so this is the
    /// only way a path segment becomes a filesystem name.
    pub fn parse(s: &str) -> Option<BlobId> {
        if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return None;
        }
        let mut out = [0u8; 32];
        hex::decode_to_slice(s, &mut out).ok()?;
        Some(BlobId(out))
    }

    pub fn hex(&self) -> String {
        hex::encode(self.0)
    }
}

// Ids never reach a log line; a stray `{:?}` must not print one either.
impl std::fmt::Debug for BlobId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlobId(..)")
    }
}

/// The one index check shared with S1's vectors: the index has the right shape and
/// SHA-256 over the whole object equals the id. Returns the chunk count.
pub fn index_matches_id(index: &[u8], id: &BlobId) -> Option<u64> {
    let chunks = index_chunks(index.len() as u64)?;
    let digest: [u8; 32] = Sha256::digest(index).into();
    if !ct_eq(&digest, &id.0) {
        return None;
    }
    Some(chunks)
}

/// Chunk count an index of `len` bytes describes, if the shape is legal.
pub fn index_chunks(len: u64) -> Option<u64> {
    if !len.is_multiple_of(HASH as u64) || len < 2 * HASH as u64 {
        return None;
    }
    let chunks = len / HASH as u64 - 1;
    (chunks <= MAX_CHUNKS).then_some(chunks)
}

/// Chunk count implied by a ciphertext length, if it is a legal blob length: every
/// chunk full but the last; the last holds at least one plaintext byte, except the
/// empty file, which is exactly one 16-byte chunk. The ONE length rule: if S1's
/// padding rule changes, this is the function that follows it.
pub fn chunks_for_ct_len(len: u64) -> Option<u64> {
    if len < TAG {
        return None;
    }
    let n = len.div_ceil(CHUNK_CT);
    let last = len - (n - 1) * CHUNK_CT;
    let last_ok = if n == 1 { last >= TAG } else { last > TAG };
    (last_ok && n <= MAX_CHUNKS).then_some(n)
}

/// Plaintext bytes in a blob of `ct_len` ciphertext bytes.
pub fn plain_len(ct_len: u64) -> Option<u64> {
    let n = chunks_for_ct_len(ct_len)?;
    Some(ct_len - n * TAG)
}

/// Length of ciphertext chunk `i` in a blob of `ct_len` bytes.
pub fn chunk_len(ct_len: u64, i: u64) -> u64 {
    let start = i * CHUNK_CT;
    (ct_len - start).min(CHUNK_CT)
}

/// Entry `i` (0-based chunk number) of the chunk hash list.
pub fn chunk_hash(index: &[u8], i: u64) -> &[u8] {
    let at = (i as usize + 1) * HASH;
    &index[at..at + HASH]
}

pub fn chunk_matches(chunk: &[u8], expected: &[u8]) -> bool {
    let digest: [u8; 32] = Sha256::digest(chunk).into();
    ct_eq(&digest, expected)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id_of(index: &[u8]) -> BlobId {
        BlobId(Sha256::digest(index).into())
    }

    #[test]
    fn ids_parse_strictly() {
        let ok = "ab".repeat(32);
        assert!(BlobId::parse(&ok).is_some());
        assert!(BlobId::parse(&ok.to_uppercase()).is_none());
        assert!(BlobId::parse(&ok[..63]).is_none());
        assert!(BlobId::parse(&format!("{ok}0")).is_none());
        assert!(BlobId::parse(&format!("{}g", &ok[..63])).is_none());
        assert!(BlobId::parse("../../../../etc/passwd").is_none());
        assert!(BlobId::parse("").is_none());
        let mut multibyte = "a".repeat(62);
        multibyte.push('é');
        assert!(BlobId::parse(&multibyte).is_none());
    }

    #[test]
    fn an_index_counts_only_if_it_hashes_to_the_id() {
        let index = vec![7u8; 64];
        let id = id_of(&index);
        assert_eq!(index_matches_id(&index, &id), Some(1));
        let mut other = index.clone();
        other[40] ^= 1;
        assert_eq!(index_matches_id(&other, &id), None);
        // The commitment entry is part of what the id binds.
        let mut commit = index.clone();
        commit[0] ^= 1;
        assert_eq!(index_matches_id(&commit, &id), None);
    }

    #[test]
    fn index_shape_is_commitment_plus_at_least_one_chunk() {
        assert_eq!(index_chunks(0), None);
        assert_eq!(index_chunks(32), None);
        assert_eq!(index_chunks(63), None);
        assert_eq!(index_chunks(64), Some(1));
        assert_eq!(index_chunks(96), Some(2));
        assert_eq!(index_chunks(32 * (MAX_CHUNKS + 1)), Some(MAX_CHUNKS));
        assert_eq!(index_chunks(32 * (MAX_CHUNKS + 2)), None);
    }

    #[test]
    fn ciphertext_geometry() {
        assert_eq!(chunks_for_ct_len(0), None);
        assert_eq!(chunks_for_ct_len(15), None);
        assert_eq!(chunks_for_ct_len(16), Some(1)); // the empty file
        assert_eq!(plain_len(16), Some(0));
        assert_eq!(chunks_for_ct_len(CHUNK_CT), Some(1));
        assert_eq!(chunks_for_ct_len(CHUNK_CT + 15), None);
        // An empty chunk after a full one: an exact multiple ends on a full chunk.
        assert_eq!(chunks_for_ct_len(CHUNK_CT + 16), None);
        assert_eq!(chunks_for_ct_len(2 * CHUNK_CT + 16), None);
        assert_eq!(chunks_for_ct_len(CHUNK_CT + 17), Some(2));
        assert_eq!(plain_len(CHUNK_CT + 17), Some(CHUNK_PLAIN + 1));
        assert_eq!(chunks_for_ct_len(MAX_CHUNKS * CHUNK_CT), Some(MAX_CHUNKS));
        assert_eq!(chunks_for_ct_len(MAX_CHUNKS * CHUNK_CT + 17), None);
        assert_eq!(chunk_len(CHUNK_CT + 20, 0), CHUNK_CT);
        assert_eq!(chunk_len(CHUNK_CT + 20, 1), 20);
    }

    proptest::proptest! {
        #[test]
        fn geometry_round_trips_any_plaintext_size(size in 0u64..(64 * CHUNK_PLAIN)) {
            let n = if size == 0 { 1 } else { size.div_ceil(CHUNK_PLAIN) };
            let ct = size + TAG * n;
            proptest::prop_assert_eq!(chunks_for_ct_len(ct), Some(n));
            proptest::prop_assert_eq!(plain_len(ct), Some(size));
            let sum: u64 = (0..n).map(|i| chunk_len(ct, i)).sum();
            proptest::prop_assert_eq!(sum, ct);
        }
    }
}
