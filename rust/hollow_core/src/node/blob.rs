//! hollow-blob1: one file as chunked AES-256-GCM ciphertext that a storage node serves by
//! byte range and any reader verifies chunk by chunk (STORAGE_NODES_PLAN.md section 4).
//!
//! Pure format code: no wire, no network, no store. Layout, frozen by the vectors in
//! `tests/blob_vectors.json` (produced by an independent Python implementation):
//! - the plaintext, zero-padded to [`padded_len`] (Padme) when sealed, in 1 MiB chunks; a 0-byte
//!   file is ONE empty chunk, so no two blobs share an id; readers also accept an unpadded blob;
//! - chunk `i` sealed under the blob key, nonce `prefix(8) || u32_be(i)`, associated data
//!   `"hollow-blob1" || u32_be(i) || u8(last) || u64_be(size)` (the TRUE size); ciphertext
//!   chunk `i` starts at `i * (1 MiB + 16)`;
//! - index (the node's `.idx`) = `commit || SHA-256(ct_0) || .. || SHA-256(ct_{n-1})` with
//!   `commit = SHA-256("hollow-blob-commit1" || key || prefix || u64_be(stored length))`;
//!   blob id = SHA-256(index).
//!
//! The commitment is what makes a signed blob pin fix the plaintext: AES-GCM alone lets one
//! ciphertext open under two chosen keys, and the key rides outside the signature. What the
//! pin does NOT fix is that the blob holds the file the post's file id names: the sender takes
//! the file id from [`SealedBlob::plain_sha256`] (same pass), and receivers complete only
//! through the file-id hash (plan 4.2, phase 1 rules).

// The send side (S5) and the node client (S4) are the callers; until they land only tests reach this.
#![cfg_attr(not(test), allow(dead_code))]

use std::fmt;
use std::io::{ErrorKind, Read};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Key, KeyInit, Nonce};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Plaintext bytes per chunk.
pub(crate) const CHUNK_PLAIN: u64 = 1 << 20;
/// AES-GCM tag bytes per chunk.
pub(crate) const TAG_LEN: u64 = 16;
/// Ciphertext bytes per full chunk: the stride of chunk offsets in a blob.
pub(crate) const CHUNK_CIPHER: u64 = CHUNK_PLAIN + TAG_LEN;
pub(crate) const HASH_LEN: usize = 32;
/// Caps every allocation a size or an index from someone else can ask for (1 TiB, 32 MiB index).
pub(crate) const MAX_CHUNKS: u32 = 1 << 20;
pub(crate) const MAX_SIZE: u64 = MAX_CHUNKS as u64 * CHUNK_PLAIN;
pub(crate) const MAX_INDEX_LEN: usize = HASH_LEN * (MAX_CHUNKS as usize + 1);

const AAD_DOMAIN: &[u8; 12] = b"hollow-blob1";
const COMMIT_DOMAIN: &[u8] = b"hollow-blob-commit1";

// The expanded AES key must die with the cipher (Cargo.toml turns on the zeroize features).
const _: () = {
    fn wiped<T: zeroize::ZeroizeOnDrop>() {}
    let _ = wiped::<aes_gcm::aes::Aes256>;
};

/// The stored (padded) plaintext length a sender seals a file of `size` bytes to: Padme
/// (Nikitin et al., PETS 2019), so a node sees a size class, never the exact size, for at
/// most 12% more bytes. `E = floor(log2 L)`, `S = floor(log2 E) + 1` (0 when `E = 0`), the
/// low `E - S` bits rounded up. Never above [`MAX_SIZE`] for a size within it (a power of two).
pub(crate) fn padded_len(size: u64) -> u64 {
    if size == 0 {
        return 0;
    }
    let e = 63 - u64::from(size.leading_zeros());
    let s = 64 - u64::from(e.leading_zeros());
    let mask = (1u64 << (e - s)) - 1;
    // Past the cap (refused by every caller) the rule has no value; never wrap.
    size.checked_add(mask).map_or(u64::MAX, |v| v & !mask)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlobError {
    /// An id, key, nonce prefix or salt that is not exactly its lowercase hex shape.
    BadHex,
    /// A size over [`MAX_SIZE`].
    TooLarge,
    /// Bytes that are not an index at all (length not 32 * (1 + chunks), chunks 1..=cap).
    BadIndexLen,
    /// The index does not hash to the blob id.
    IdMismatch,
    /// A well-formed index for the id, but not for the BlobRef's size.
    SizeMismatch,
    /// The index was not committed to this key and nonce prefix.
    KeyMismatch,
    BadChunkIndex,
    BadChunkLen,
    /// A chunk's ciphertext is not the one the index lists.
    ChunkHash,
    /// A listed chunk that fails AES-GCM: the author sealed it wrong.
    ChunkAuth,
    /// Padding that is not all zero.
    PadNotZero,
    /// A plaintext range that is empty, reversed or past the end.
    BadRange,
    /// A ciphertext length no blob has.
    BadCipherLen,
    /// The input ended before the declared bytes.
    ShortInput,
    /// The input held more than the declared bytes.
    LongInput,
    /// Bytes that do not re-seal to the pinned index (another file, or a changed one).
    ResealMismatch,
    Seal,
    Rng,
    Io(String),
    Sink(String),
}

/// Whose fault a reader's failure is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The bytes' source (a node, a member) served something wrong: try the next source.
    Source,
    /// The BlobRef or its author: every source fails alike, so strip the BlobRef; no
    /// fall-over, no health mark against a node, no repair.
    Ref,
    /// Our own caller, sink or machine.
    Local,
}

impl BlobError {
    /// A [`BlobError::ResealMismatch`] on bytes that DID pass the file id's hash convicts the
    /// author instead (the pin and the file id name two files); that call is the caller's.
    pub(crate) fn fault(&self) -> Fault {
        use BlobError::*;
        match self {
            BadIndexLen | IdMismatch | BadChunkLen | ChunkHash | BadCipherLen | ShortInput | LongInput
            | ResealMismatch | Io(_) => Fault::Source,
            BadHex | TooLarge | SizeMismatch | KeyMismatch | ChunkAuth | PadNotZero => Fault::Ref,
            BadChunkIndex | BadRange | Seal | Rng | Sink(_) => Fault::Local,
        }
    }
}

impl fmt::Display for BlobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlobError::Io(e) => write!(f, "blob read failed: {e}"),
            BlobError::Sink(e) => write!(f, "blob sink failed: {e}"),
            other => write!(f, "blob refused: {other:?}"),
        }
    }
}

// ── hex (lowercase only, one spelling per value; no branch or table on the digits) ──

/// Decodes exactly `out.len() * 2` lowercase hex digits. The digit values never steer a
/// branch or an index, since key hex goes through here.
fn decode_hex_into(s: &str, out: &mut [u8]) -> Result<(), BlobError> {
    let b = s.as_bytes();
    if b.len() != out.len() * 2 {
        return Err(BlobError::BadHex);
    }
    let mut bad = 0i32;
    let (pairs, _) = b.as_chunks::<2>();
    for (o, pair) in out.iter_mut().zip(pairs) {
        let (hi, hi_ok) = nibble(pair[0]);
        let (lo, lo_ok) = nibble(pair[1]);
        bad |= (hi_ok & lo_ok) ^ 1;
        *o = ((hi << 4) | lo) as u8;
    }
    if bad != 0 {
        out.iter_mut().for_each(|o| *o = 0);
        return Err(BlobError::BadHex);
    }
    Ok(())
}

/// (value, 1) for `0-9a-f`, (garbage, 0) otherwise.
fn nibble(c: u8) -> (i32, i32) {
    let c = i32::from(c);
    let d = c - 0x30;
    let a = c - 0x61;
    let is_d = ((d | (9 - d)) >> 31) + 1;
    let is_a = ((a | (5 - a)) >> 31) + 1;
    ((d & -is_d) | ((a + 10) & -is_a), is_d | is_a)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(hex_digit(b >> 4));
        s.push(hex_digit(b & 0x0f));
    }
    s
}

fn hex_digit(n: u8) -> char {
    let n = i16::from(n);
    char::from((n + 0x30 + (((9 - n) >> 8) & 0x27)) as u8)
}

fn ct_same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

// ── values ──────────────────────────────────────────────────────────────────

/// A blob id. Debug is redacted so a `{:?}` cannot carry an id into a log line.
#[derive(Clone, Copy)]
pub(crate) struct BlobId([u8; 32]);

impl BlobId {
    pub(crate) fn parse(s: &str) -> Result<BlobId, BlobError> {
        let mut out = [0u8; 32];
        decode_hex_into(s, &mut out)?;
        Ok(BlobId(out))
    }

    pub(crate) fn hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The id an index names: SHA-256 over the whole `.idx` object.
    pub(crate) fn of_index(index: &[u8]) -> BlobId {
        BlobId(sha256(index))
    }
}

impl PartialEq for BlobId {
    fn eq(&self, other: &Self) -> bool {
        ct_same(&self.0, &other.0)
    }
}

impl Eq for BlobId {}

impl fmt::Debug for BlobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BlobId(..)")
    }
}

/// The per-file blob key; wiped on drop, never printed, never cloned (one owner, so one
/// key never quietly seals a second plaintext).
pub(crate) struct BlobKey(Zeroizing<[u8; 32]>);

impl BlobKey {
    fn generate() -> Result<BlobKey, BlobError> {
        let mut k = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut k[..]).map_err(|_| BlobError::Rng)?;
        Ok(BlobKey(k))
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: &[u8; 32]) -> BlobKey {
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(bytes);
        BlobKey(k)
    }

    pub(crate) fn parse(s: &str) -> Result<BlobKey, BlobError> {
        let mut k = Zeroizing::new([0u8; 32]);
        decode_hex_into(s, &mut k[..])?;
        Ok(BlobKey(k))
    }

    pub(crate) fn hex(&self) -> Zeroizing<String> {
        Zeroizing::new(encode_hex(&self.0[..]))
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&self.0[..]))
    }
}

impl fmt::Debug for BlobKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BlobKey(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NoncePrefix([u8; 8]);

impl NoncePrefix {
    fn generate() -> Result<NoncePrefix, BlobError> {
        let mut p = [0u8; 8];
        getrandom::fill(&mut p).map_err(|_| BlobError::Rng)?;
        Ok(NoncePrefix(p))
    }

    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: [u8; 8]) -> NoncePrefix {
        NoncePrefix(bytes)
    }

    pub(crate) fn parse(s: &str) -> Result<NoncePrefix, BlobError> {
        let mut p = [0u8; 8];
        decode_hex_into(s, &mut p)?;
        Ok(NoncePrefix(p))
    }

    pub(crate) fn hex(&self) -> String {
        encode_hex(&self.0)
    }
}

/// The 16-byte pin salt a BlobRef carries (32 lowercase hex).
pub(crate) fn parse_salt(s: &str) -> Result<[u8; 16], BlobError> {
    let mut out = [0u8; 16];
    decode_hex_into(s, &mut out)?;
    Ok(out)
}

/// The commitment a message signs for this blob: W1's [`blob_pin`] over the id's hex,
/// the one definition (`crypto_handler`), never a second.
///
/// [`blob_pin`]: crate::node::crypto_handler::blob_pin
pub(crate) fn pin(salt: &[u8; 16], id: &BlobId, size: u64) -> String {
    crate::node::crypto_handler::blob_pin(salt, &id.hex(), size)
}

/// What the index's head holds for `key`, `prefix` and the stored (padded or exact) length:
/// it fixes the one key that opens the blob AND which of the two lengths it was sealed to.
pub(crate) fn key_commitment(key: &BlobKey, prefix: &NoncePrefix, stored: u64) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(COMMIT_DOMAIN);
    h.update(&key.0[..]);
    h.update(prefix.0);
    h.update(stored.to_be_bytes());
    h.finalize().into()
}

fn chunk_nonce(prefix: &NoncePrefix, index: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(&prefix.0);
    n[8..].copy_from_slice(&index.to_be_bytes());
    n
}

fn chunk_aad(index: u32, last: bool, size: u64) -> [u8; 25] {
    let mut a = [0u8; 25];
    a[..12].copy_from_slice(AAD_DOMAIN);
    a[12..16].copy_from_slice(&index.to_be_bytes());
    a[16] = u8::from(last);
    a[17..].copy_from_slice(&size.to_be_bytes());
    a
}

// ── geometry ────────────────────────────────────────────────────────────────

fn chunks_for(stored: u64) -> u64 {
    if stored == 0 { 1 } else { stored.div_ceil(CHUNK_PLAIN) }
}

/// Where every chunk of a blob of one true plaintext size sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Geometry {
    size: u64,
    stored: u64,
    chunks: u32,
}

/// The chunks and bytes a plaintext range needs. `cipher_start..cipher_end` (half-open) is
/// what to fetch; of the plaintext those chunks open to, drop `skip` bytes and keep `len`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) first: u32,
    pub(crate) last: u32,
    pub(crate) cipher_start: u64,
    pub(crate) cipher_end: u64,
    pub(crate) skip: u64,
    pub(crate) len: u64,
}

/// What a ciphertext length alone tells a node: the chunk count and the stored length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CipherShape {
    pub(crate) chunks: u32,
    pub(crate) stored: u64,
}

/// The shape of a whole blob's ciphertext of `len` bytes, refusing lengths no blob has (a
/// tail shorter than a tag, an empty chunk after a full one). Any stored length is a shape:
/// whether it is padded or exact for its size is the reader's check, which knows the size.
pub(crate) fn cipher_shape(len: u64) -> Result<CipherShape, BlobError> {
    if len < TAG_LEN {
        return Err(BlobError::BadCipherLen);
    }
    let chunks = len.div_ceil(CHUNK_CIPHER);
    if chunks > u64::from(MAX_CHUNKS) {
        return Err(BlobError::BadCipherLen);
    }
    let stored = len.checked_sub(TAG_LEN * chunks).ok_or(BlobError::BadCipherLen)?;
    if chunks_for(stored) != chunks || stored > MAX_SIZE {
        return Err(BlobError::BadCipherLen);
    }
    Ok(CipherShape { chunks: chunks as u32, stored })
}

impl Geometry {
    /// The geometry a sender seals `size` bytes to (padded).
    pub(crate) fn for_size(size: u64) -> Result<Geometry, BlobError> {
        if size > MAX_SIZE {
            return Err(BlobError::TooLarge);
        }
        Geometry::with_stored(size, padded_len(size))
    }

    /// `size` bytes sealed with no padding: what a reader still accepts.
    pub(crate) fn exact(size: u64) -> Result<Geometry, BlobError> {
        if size > MAX_SIZE {
            return Err(BlobError::TooLarge);
        }
        Geometry::with_stored(size, size)
    }

    /// The only two geometries a reader accepts for a pinned `size`, padded first (equal
    /// when padding adds nothing).
    pub(crate) fn accepted(size: u64) -> Result<[Geometry; 2], BlobError> {
        Ok([Geometry::for_size(size)?, Geometry::exact(size)?])
    }

    fn with_stored(size: u64, stored: u64) -> Result<Geometry, BlobError> {
        if stored < size || stored > MAX_SIZE {
            return Err(BlobError::TooLarge);
        }
        Ok(Geometry { size, stored, chunks: chunks_for(stored) as u32 })
    }

    /// The true plaintext size.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    /// The sealed plaintext length, padding included.
    pub(crate) fn stored(&self) -> u64 {
        self.stored
    }

    pub(crate) fn chunks(&self) -> u32 {
        self.chunks
    }

    /// The whole blob's ciphertext length.
    pub(crate) fn cipher_len(&self) -> u64 {
        self.stored + TAG_LEN * u64::from(self.chunks)
    }

    /// The index's exact length: what a fetch of the `.idx` may read (plus one byte to see
    /// that the node sent no more).
    pub(crate) fn index_len(&self) -> usize {
        HASH_LEN * (self.chunks as usize + 1)
    }

    pub(crate) fn is_last(&self, i: u32) -> bool {
        i.checked_add(1) == Some(self.chunks)
    }

    /// Stored plaintext bytes in chunk `i`, padding included.
    pub(crate) fn plain_len(&self, i: u32) -> Option<u64> {
        if i >= self.chunks {
            return None;
        }
        if self.is_last(i) {
            Some(self.stored - u64::from(i) * CHUNK_PLAIN)
        } else {
            Some(CHUNK_PLAIN)
        }
    }

    /// True (unpadded) plaintext bytes in chunk `i`.
    fn true_len(&self, i: u32) -> Option<u64> {
        let stored = self.plain_len(i)?;
        Some(stored.min(self.size.saturating_sub(u64::from(i) * CHUNK_PLAIN)))
    }

    pub(crate) fn chunk_cipher_len(&self, i: u32) -> Option<u64> {
        self.plain_len(i).map(|p| p + TAG_LEN)
    }

    pub(crate) fn cipher_offset(&self, i: u32) -> Option<u64> {
        (i < self.chunks).then(|| u64::from(i) * CHUNK_CIPHER)
    }

    /// The span of the half-open plaintext range `start..end`; empty, reversed or
    /// past-the-end ranges refuse.
    pub(crate) fn span(&self, start: u64, end: u64) -> Result<Span, BlobError> {
        if start >= end || end > self.size {
            return Err(BlobError::BadRange);
        }
        let first = (start / CHUNK_PLAIN) as u32;
        let last = ((end - 1) / CHUNK_PLAIN) as u32;
        let cipher_end = u64::from(last) * CHUNK_CIPHER + self.chunk_cipher_len(last).ok_or(BlobError::BadRange)?;
        Ok(Span {
            first,
            last,
            cipher_start: u64::from(first) * CHUNK_CIPHER,
            cipher_end,
            skip: start - u64::from(first) * CHUNK_PLAIN,
            len: end - start,
        })
    }

    /// Every chunk (padding too), all plaintext; an empty blob still has its one chunk.
    pub(crate) fn full_span(&self) -> Span {
        Span { first: 0, last: self.chunks - 1, cipher_start: 0, cipher_end: self.cipher_len(), skip: 0, len: self.size }
    }
}

// ── index ───────────────────────────────────────────────────────────────────

/// The chunk count an index of `len` bytes holds: a commitment plus at least one hash.
pub(crate) fn chunks_in_index(len: usize) -> Result<u32, BlobError> {
    if !len.is_multiple_of(HASH_LEN) || !(2 * HASH_LEN..=MAX_INDEX_LEN).contains(&len) {
        return Err(BlobError::BadIndexLen);
    }
    Ok((len / HASH_LEN - 1) as u32)
}

/// A shape-checked `.idx` object.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BlobIndex {
    bytes: Vec<u8>,
}

impl BlobIndex {
    pub(crate) fn parse(bytes: Vec<u8>) -> Result<BlobIndex, BlobError> {
        chunks_in_index(bytes.len())?;
        Ok(BlobIndex { bytes })
    }

    /// An index that is well formed AND hashes to `id`: the check a node makes on upload.
    pub(crate) fn verify(id: &BlobId, bytes: Vec<u8>) -> Result<BlobIndex, BlobError> {
        let index = BlobIndex::parse(bytes)?;
        if index.id() != *id {
            return Err(BlobError::IdMismatch);
        }
        Ok(index)
    }

    pub(crate) fn id(&self) -> BlobId {
        BlobId::of_index(&self.bytes)
    }

    pub(crate) fn chunks(&self) -> u32 {
        (self.bytes.len() / HASH_LEN - 1) as u32
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn commitment(&self) -> &[u8] {
        self.bytes.get(..HASH_LEN).unwrap_or(&[])
    }

    fn chunk_hash(&self, i: u32) -> Option<&[u8]> {
        let at = HASH_LEN * (i as usize + 1);
        self.bytes.get(at..at + HASH_LEN)
    }
}

impl fmt::Debug for BlobIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobIndex({} chunks)", self.chunks())
    }
}

// ── sealing ─────────────────────────────────────────────────────────────────

/// A sealed blob: what the sender keeps (key, prefix, size, and the plaintext SHA-256 the
/// file id must be built from) and what the node gets (index).
#[derive(Debug)]
pub(crate) struct SealedBlob {
    pub(crate) id: BlobId,
    pub(crate) index: BlobIndex,
    pub(crate) key: BlobKey,
    pub(crate) prefix: NoncePrefix,
    pub(crate) size: u64,
    /// SHA-256 of exactly the bytes sealed, from the same read.
    pub(crate) plain_sha256: [u8; 32],
}

/// Seals exactly `size` bytes from `reader` under a FRESH key and prefix, the only way new
/// blob material comes to exist (no caller picks a key: production never seals twice under
/// one key except through the verified [`BlobOpener::reseal`]), handing each ciphertext
/// chunk to `sink` in order. A reader yielding fewer or more bytes refuses.
pub(crate) fn encrypt<R: Read>(
    reader: R,
    size: u64,
    sink: impl FnMut(u32, &[u8]) -> Result<(), String>,
) -> Result<SealedBlob, BlobError> {
    let geo = Geometry::for_size(size)?;
    seal_new(geo, BlobKey::generate()?, NoncePrefix::generate()?, reader, sink)
}

fn seal_new<R: Read>(
    geo: Geometry,
    key: BlobKey,
    prefix: NoncePrefix,
    reader: R,
    sink: impl FnMut(u32, &[u8]) -> Result<(), String>,
) -> Result<SealedBlob, BlobError> {
    let mut index = Vec::with_capacity(geo.index_len());
    index.extend_from_slice(&key_commitment(&key, &prefix, geo.stored));
    let plain_sha256 = seal_chunks(&key.cipher(), &prefix, geo, reader, sink, |_, h| {
        index.extend_from_slice(h);
        Ok(())
    })?;
    let index = BlobIndex { bytes: index };
    Ok(SealedBlob { id: index.id(), index, key, prefix, size: geo.size, plain_sha256 })
}

/// The one sealing loop. `judge` sees each chunk's ciphertext hash BEFORE `sink` sees the
/// chunk. Returns the SHA-256 of the true plaintext read.
fn seal_chunks<R: Read>(
    cipher: &Aes256Gcm,
    prefix: &NoncePrefix,
    geo: Geometry,
    mut reader: R,
    mut sink: impl FnMut(u32, &[u8]) -> Result<(), String>,
    mut judge: impl FnMut(u32, &[u8; 32]) -> Result<(), BlobError>,
) -> Result<[u8; 32], BlobError> {
    let mut plain = Sha256::new();
    let mut buf = Zeroizing::new(vec![0u8; geo.stored.min(CHUNK_PLAIN) as usize]);
    for i in 0..geo.chunks {
        let len = geo.plain_len(i).ok_or(BlobError::BadChunkIndex)? as usize;
        let real = geo.true_len(i).ok_or(BlobError::BadChunkIndex)? as usize;
        let piece = buf.get_mut(..len).ok_or(BlobError::BadChunkLen)?;
        let (body, _) = piece.split_at_mut(real.min(len));
        read_full(&mut reader, body)?;
        plain.update(&*body);
        let ct = seal_one(cipher, prefix, geo, i, piece, real)?;
        judge(i, &sha256(&ct))?;
        sink(i, &ct).map_err(BlobError::Sink)?;
    }
    expect_end(&mut reader)?;
    Ok(plain.finalize().into())
}

/// Seals chunk `i` from `piece` (its stored length; the first `real` bytes are the true
/// plaintext, the rest is zeroed here). The one place a chunk's nonce and AD are chosen.
fn seal_one(cipher: &Aes256Gcm, prefix: &NoncePrefix, geo: Geometry, i: u32, piece: &mut [u8], real: usize) -> Result<Vec<u8>, BlobError> {
    if let Some(pad) = piece.get_mut(real..) {
        pad.iter_mut().for_each(|b| *b = 0);
    }
    let aad = chunk_aad(i, geo.is_last(i), geo.size);
    cipher
        .encrypt(Nonce::from_slice(&chunk_nonce(prefix, i)), Payload { msg: piece, aad: &aad })
        .map_err(|_| BlobError::Seal)
}

fn read_full<R: Read>(reader: &mut R, mut out: &mut [u8]) -> Result<(), BlobError> {
    while !out.is_empty() {
        match reader.read(out) {
            Ok(0) => return Err(BlobError::ShortInput),
            Ok(n) => out = out.get_mut(n..).ok_or(BlobError::LongInput)?,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(BlobError::Io(e.to_string())),
        }
    }
    Ok(())
}

fn expect_end<R: Read>(reader: &mut R) -> Result<(), BlobError> {
    let mut one = [0u8; 1];
    loop {
        match reader.read(&mut one) {
            Ok(0) => return Ok(()),
            Ok(_) => return Err(BlobError::LongInput),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(BlobError::Io(e.to_string())),
        }
    }
}

// ── opening ─────────────────────────────────────────────────────────────────

/// Whether `index` was sealed to `geometry` under this key and prefix: its chunk count, and
/// its head committing to the key, prefix and stored length (constant time). The one place
/// that decides which key and length open a blob.
fn commits_to(index: &BlobIndex, key: &BlobKey, prefix: &NoncePrefix, geometry: &Geometry) -> bool {
    index.chunks() == geometry.chunks && ct_same(index.commitment(), &key_commitment(key, prefix, geometry.stored))
}

/// A blob a reader may open: its index has the shape of an index, hashed to the id, fits
/// the size and was committed to this key and prefix, all before any chunk is touched.
/// Every chunk is then checked against the index BEFORE it is decrypted.
pub(crate) struct BlobOpener {
    cipher: Aes256Gcm,
    prefix: NoncePrefix,
    geometry: Geometry,
    index: BlobIndex,
}

impl BlobOpener {
    /// The checks run in fault order: the node's (shape, id) before the BlobRef's (size,
    /// key), so a junk index never reads as a lying author. The geometry is whichever of
    /// [`Geometry::accepted`] the commitment names; no third length opens. The caller
    /// fetches `index` only for a BlobRef whose size already matched the committed file, at
    /// most `Geometry::index_len() + 1` bytes of the larger accepted geometry.
    pub(crate) fn new(
        id: &BlobId,
        key: &BlobKey,
        prefix: &NoncePrefix,
        size: u64,
        index: Vec<u8>,
    ) -> Result<BlobOpener, BlobError> {
        let index = BlobIndex::verify(id, index)?;
        let accepted = Geometry::accepted(size)?;
        if !accepted.iter().any(|g| g.chunks == index.chunks()) {
            return Err(BlobError::SizeMismatch);
        }
        let geometry = accepted
            .into_iter()
            .find(|g| commits_to(&index, key, prefix, g))
            .ok_or(BlobError::KeyMismatch)?;
        Ok(BlobOpener { cipher: key.cipher(), prefix: *prefix, geometry, index })
    }

    /// An opener for a geometry neither accepted length gives (padding-rule tests).
    #[cfg(test)]
    fn with_geometry(
        geometry: Geometry,
        key: &BlobKey,
        prefix: &NoncePrefix,
        index: BlobIndex,
    ) -> Result<BlobOpener, BlobError> {
        if !commits_to(&index, key, prefix, &geometry) {
            return Err(BlobError::KeyMismatch);
        }
        Ok(BlobOpener { cipher: key.cipher(), prefix: *prefix, geometry, index })
    }

    pub(crate) fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Chunk `i`'s stored plaintext (padding included) from its exact ciphertext.
    pub(crate) fn open_chunk(&self, i: u32, ct: &[u8]) -> Result<Zeroizing<Vec<u8>>, BlobError> {
        let want = self.geometry.chunk_cipher_len(i).ok_or(BlobError::BadChunkIndex)?;
        if ct.len() as u64 != want {
            return Err(BlobError::BadChunkLen);
        }
        let listed = self.index.chunk_hash(i).ok_or(BlobError::BadChunkIndex)?;
        if !ct_same(listed, &sha256(ct)) {
            return Err(BlobError::ChunkHash);
        }
        let aad = chunk_aad(i, self.geometry.is_last(i), self.geometry.size);
        let pt = self
            .cipher
            .decrypt(Nonce::from_slice(&chunk_nonce(&self.prefix, i)), Payload { msg: ct, aad: &aad })
            .map(Zeroizing::new)
            .map_err(|_| BlobError::ChunkAuth)?;
        let real = self.geometry.true_len(i).ok_or(BlobError::BadChunkIndex)? as usize;
        if pt.get(real..).is_none_or(|pad| pad.iter().any(|&b| b != 0)) {
            return Err(BlobError::PadNotZero);
        }
        Ok(pt)
    }

    /// Opens plaintext `start..end` from `reader`, which must hold exactly that range's
    /// span (`Geometry::span`), handing verified plaintext to `sink` chunk by chunk. A
    /// failed chunk stops before any of its bytes reach the sink. Bytes shown from a range
    /// are provisional until a full read (or the file id's hash) completes the file.
    pub(crate) fn read_range<R: Read>(
        &self,
        start: u64,
        end: u64,
        reader: R,
        sink: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), BlobError> {
        let span = self.geometry.span(start, end)?;
        self.read_span(&span, reader, sink).map(|_| ())
    }

    /// Opens the whole blob from its whole ciphertext, returning the plaintext SHA-256 for
    /// the file id's completion check.
    pub(crate) fn read_all<R: Read>(
        &self,
        reader: R,
        sink: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<[u8; 32], BlobError> {
        self.read_span(&self.geometry.full_span(), reader, sink)
    }

    fn read_span<R: Read>(
        &self,
        span: &Span,
        mut reader: R,
        mut sink: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<[u8; 32], BlobError> {
        let start = u64::from(span.first) * CHUNK_PLAIN + span.skip;
        let end = start + span.len;
        let mut plain = Sha256::new();
        let mut buf = Zeroizing::new(vec![0u8; self.geometry.cipher_len().min(CHUNK_CIPHER) as usize]);
        for i in span.first..=span.last {
            let len = self.geometry.chunk_cipher_len(i).ok_or(BlobError::BadChunkIndex)? as usize;
            let ct = buf.get_mut(..len).ok_or(BlobError::BadChunkLen)?;
            read_full(&mut reader, ct)?;
            let pt = self.open_chunk(i, ct)?;
            let base = u64::from(i) * CHUNK_PLAIN;
            let lo = start.saturating_sub(base).min(pt.len() as u64) as usize;
            let hi = end.saturating_sub(base).min(pt.len() as u64) as usize;
            let keep = pt.get(lo..hi).ok_or(BlobError::BadRange)?;
            if !keep.is_empty() {
                plain.update(keep);
                sink(keep).map_err(BlobError::Sink)?;
            }
        }
        expect_end(&mut reader)?;
        Ok(plain.finalize().into())
    }

    /// Re-seals plaintext a holder got some other way (a member, our own at-rest copy)
    /// under this blob's key and checks every chunk against the pinned index before `sink`
    /// sees it, refusing at the first difference: the one production path that seals under
    /// an existing key, and it can only reproduce the pinned ciphertext. Returns the
    /// plaintext SHA-256.
    pub(crate) fn reseal<R: Read>(
        &self,
        reader: R,
        sink: impl FnMut(u32, &[u8]) -> Result<(), String>,
    ) -> Result<[u8; 32], BlobError> {
        seal_chunks(&self.cipher, &self.prefix, self.geometry, reader, sink, |i, h| {
            match self.index.chunk_hash(i) {
                Some(listed) if ct_same(listed, h) => Ok(()),
                _ => Err(BlobError::ResealMismatch),
            }
        })
    }

    /// [`BlobOpener::reseal`] for one chunk: `plain` is chunk `i`'s TRUE plaintext (no
    /// padding); its ciphertext is returned only when its hash is index entry `i`.
    pub(crate) fn reseal_chunk(&self, i: u32, plain: &[u8]) -> Result<Vec<u8>, BlobError> {
        let len = self.geometry.plain_len(i).ok_or(BlobError::BadChunkIndex)? as usize;
        let real = self.geometry.true_len(i).ok_or(BlobError::BadChunkIndex)? as usize;
        if plain.len() != real {
            return Err(BlobError::ResealMismatch);
        }
        let mut piece = Zeroizing::new(vec![0u8; len]);
        piece.get_mut(..real).ok_or(BlobError::BadChunkLen)?.copy_from_slice(plain);
        let ct = seal_one(&self.cipher, &self.prefix, self.geometry, i, &mut piece, real)?;
        match self.index.chunk_hash(i) {
            Some(listed) if ct_same(listed, &sha256(&ct)) => Ok(ct),
            _ => Err(BlobError::ResealMismatch),
        }
    }

    /// True plaintext bytes in chunk `i` (what [`BlobOpener::reseal_chunk`] takes).
    pub(crate) fn true_len(&self, i: u32) -> Option<u64> {
        self.geometry.true_len(i)
    }

    /// Whether `reader` holds exactly the plaintext this blob seals.
    pub(crate) fn reseal_matches<R: Read>(&self, reader: R) -> Result<[u8; 32], BlobError> {
        self.reseal(reader, |_, _| Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("../../tests/blob_vectors.json");

    fn vectors() -> serde_json::Value {
        serde_json::from_str(VECTORS).expect("blob_vectors.json parses")
    }

    fn s<'a>(v: &'a serde_json::Value, k: &str) -> &'a str {
        v[k].as_str().unwrap_or_else(|| panic!("vector field {k}"))
    }

    fn u(v: &serde_json::Value, k: &str) -> u64 {
        v[k].as_u64().unwrap_or_else(|| panic!("vector field {k}"))
    }

    fn pattern(size: u64) -> Vec<u8> {
        (0..size).map(|j| (j % 251) as u8).collect()
    }

    fn unhex(h: &str) -> Vec<u8> {
        hex::decode(h).expect("vector hex")
    }

    fn key(seed: u8) -> BlobKey {
        BlobKey::from_bytes(&[seed; 32])
    }

    fn prefix(seed: u8) -> NoncePrefix {
        NoncePrefix::from_bytes([seed; 8])
    }

    /// Seals `data` and returns the blob with its whole ciphertext.
    fn seal(data: &[u8], k: BlobKey, p: NoncePrefix) -> (SealedBlob, Vec<u8>) {
        seal_geo(Geometry::for_size(data.len() as u64).expect("geo"), data, k, p)
    }

    fn seal_geo(geo: Geometry, data: &[u8], k: BlobKey, p: NoncePrefix) -> (SealedBlob, Vec<u8>) {
        let mut ct = Vec::new();
        let mut next = 0u32;
        let blob = seal_new(geo, k, p, data, |i, c| {
            assert_eq!(i, next, "chunks reach the sink in order");
            next += 1;
            ct.extend_from_slice(c);
            Ok(())
        })
        .expect("seal");
        (blob, ct)
    }

    fn opener(b: &SealedBlob) -> BlobOpener {
        BlobOpener::new(&b.id, &b.key, &b.prefix, b.size, b.index.as_bytes().to_vec()).expect("opens")
    }

    fn open_all(o: &BlobOpener, ct: &[u8]) -> Result<Vec<u8>, BlobError> {
        let mut out = Vec::new();
        o.read_all(ct, |p| {
            out.extend_from_slice(p);
            Ok(())
        })?;
        Ok(out)
    }

    fn open_range(o: &BlobOpener, ct: &[u8], a: u64, b: u64) -> Result<Vec<u8>, BlobError> {
        let span = o.geometry().span(a, b)?;
        let mut out = Vec::new();
        let body = &ct[span.cipher_start as usize..span.cipher_end as usize];
        o.read_range(a, b, body, |p| {
            out.extend_from_slice(p);
            Ok(())
        })?;
        Ok(out)
    }

    /// A tiny deterministic generator: the property tests replay the same inputs every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            if n == 0 { 0 } else { self.next() % n }
        }
    }

    // ── KATs: the independent Python implementation (.team/kat.py in track S1) ──

    #[test]
    fn s1_kat_cases_seal_to_the_vectors_and_open_back() {
        let v = vectors();
        assert_eq!(u(&v, "chunk"), CHUNK_PLAIN);
        assert_eq!(u(&v, "tag"), TAG_LEN);
        assert_eq!(u(&v, "max_chunks"), u64::from(MAX_CHUNKS));
        let cases = v["cases"].as_array().expect("cases");
        assert_eq!(cases.len(), 11);
        for c in cases {
            let name = s(c, "name");
            let k = BlobKey::parse(s(c, "key")).expect("key");
            let p = NoncePrefix::parse(s(c, "nonce_prefix")).expect("prefix");
            let size = u(c, "size");
            let stored = u(c, "stored");
            let data = pattern(size);
            assert_eq!(hex::encode(key_commitment(&k, &p, stored)), s(c, "commit"), "{name} commit");
            let padded = c["padded"].as_bool().expect("padded");
            let geo = if padded { Geometry::for_size(size) } else { Geometry::exact(size) }.expect("geometry");
            assert_eq!(geo.stored(), stored, "{name} stored length");
            let (blob, ct) = seal_geo(geo, &data, k, p);
            assert_eq!(u64::from(blob.index.chunks()), u(c, "chunks"), "{name} chunks");
            assert_eq!(hex::encode(blob.index.as_bytes()), s(c, "index"), "{name} index");
            assert_eq!(blob.id.hex(), s(c, "id"), "{name} id");
            assert_eq!(hex::encode(blob.plain_sha256), s(c, "plain_sha256"), "{name} plaintext hash");
            assert_eq!(ct.len() as u64, u(c, "cipher_len"), "{name} cipher len");
            assert_eq!(hex::encode(sha256(&ct)), s(c, "cipher_sha256"), "{name} ciphertext");
            if let Some(whole) = c["ciphertext"].as_str() {
                assert_eq!(hex::encode(&ct), whole, "{name} ciphertext bytes");
            }
            let last = geo.chunks() - 1;
            assert_eq!(hex::encode(chunk_nonce(&blob.prefix, 0)), s(c, "first_nonce"), "{name}");
            assert_eq!(hex::encode(chunk_aad(0, geo.is_last(0), size)), s(c, "first_aad"), "{name}");
            assert_eq!(hex::encode(chunk_nonce(&blob.prefix, last)), s(c, "last_nonce"), "{name}");
            assert_eq!(hex::encode(chunk_aad(last, true, size)), s(c, "last_aad"), "{name}");
            assert_eq!(geo.cipher_len(), ct.len() as u64);
            assert_eq!(cipher_shape(ct.len() as u64), Ok(CipherShape { chunks: geo.chunks(), stored }), "{name}");
            // The reader opens the vector's own index, not one this code produced.
            let id = BlobId::parse(s(c, "id")).expect("id");
            let o = BlobOpener::new(&id, &blob.key, &blob.prefix, size, unhex(s(c, "index"))).expect("opens");
            let mut got = Vec::new();
            let hash = o.read_all(&ct[..], |p| {
                got.extend_from_slice(p);
                Ok(())
            });
            assert_eq!(hex::encode(hash.expect("reads")), s(c, "plain_sha256"), "{name}");
            assert_eq!(got, data, "{name} plaintext");
        }
    }

    #[test]
    fn s1_kat_pins_match_w1() {
        for p in vectors()["pins"].as_array().expect("pins") {
            let salt = parse_salt(s(p, "salt")).expect("salt");
            let id = BlobId::parse(s(p, "id")).expect("id");
            assert_eq!(pin(&salt, &id, u(p, "size")), s(p, "pin"));
        }
    }

    #[test]
    fn s1_kat_cipher_shapes() {
        for g in vectors()["geometry"].as_array().expect("geometry") {
            let len = u(g, "cipher_len");
            match cipher_shape(len) {
                Ok(shape) => {
                    assert!(g["ok"].as_bool().expect("ok"), "{len} must refuse");
                    assert_eq!(u64::from(shape.chunks), u(g, "chunks"), "{len}");
                    assert_eq!(shape.stored, u(g, "stored"), "{len}");
                }
                Err(e) => {
                    assert!(!g["ok"].as_bool().expect("ok"), "{len} must parse");
                    assert_eq!(e, BlobError::BadCipherLen);
                }
            }
        }
    }

    #[test]
    fn s1_kat_index_shapes_and_checks() {
        let v = vectors();
        for i in v["index_shapes"].as_array().expect("shapes") {
            let len = u(i, "len") as usize;
            match chunks_in_index(len) {
                Ok(n) => {
                    assert!(i["ok"].as_bool().expect("ok"), "{len} must refuse");
                    assert_eq!(u64::from(n), u(i, "chunks"));
                }
                Err(e) => {
                    assert!(!i["ok"].as_bool().expect("ok"), "{len} must parse");
                    assert_eq!(e, BlobError::BadIndexLen);
                }
            }
        }
        for c in v["index_checks"].as_array().expect("checks") {
            let id = BlobId::parse(s(c, "id")).expect("id");
            let ok = BlobIndex::verify(&id, unhex(s(c, "index"))).is_ok();
            assert_eq!(ok, c["ok"].as_bool().expect("ok"), "{}", s(c, "name"));
        }
    }

    #[test]
    fn s1_kat_ranges() {
        for r in vectors()["ranges"].as_array().expect("ranges") {
            let (size, a, b) = (u(r, "size"), u(r, "start"), u(r, "end"));
            let got = Geometry::for_size(size).expect("size").span(a, b);
            if r["ok"].as_bool().expect("ok") {
                let want = Span {
                    first: u(r, "first") as u32,
                    last: u(r, "last") as u32,
                    cipher_start: u(r, "cipher_start"),
                    cipher_end: u(r, "cipher_end"),
                    skip: u(r, "skip"),
                    len: u(r, "len"),
                };
                assert_eq!(got, Ok(want), "{size} {a}..{b}");
            } else {
                assert_eq!(got, Err(BlobError::BadRange), "{size} {a}..{b}");
            }
        }
    }

    #[test]
    fn s1_kat_hex_shapes() {
        for h in vectors()["hex"].as_array().expect("hex") {
            let input = s(h, "input");
            let ok = match s(h, "kind") {
                "id" => BlobId::parse(input).is_ok(),
                "key" => BlobKey::parse(input).is_ok(),
                "nonce_prefix" => NoncePrefix::parse(input).is_ok(),
                "salt" => parse_salt(input).is_ok(),
                other => panic!("kind {other}"),
            };
            assert_eq!(ok, h["ok"].as_bool().expect("ok"), "{input:?}");
        }
    }

    /// One ciphertext that AES-GCM opens under two keys (built in Python by solving the tag
    /// equation, the library confirming both). The commitment is what refuses the second key,
    /// before any chunk is decrypted.
    #[test]
    fn s1_kat_two_keys_meeting_the_same_chunk_hashes_open_only_under_the_committed_one() {
        let v = vectors();
        let m = &v["salamander"];
        let (ka, kb) = (BlobKey::parse(s(m, "key_a")).expect("a"), BlobKey::parse(s(m, "key_b")).expect("b"));
        let p = NoncePrefix::parse(s(m, "nonce_prefix")).expect("prefix");
        let size = u(m, "size");
        let ct = unhex(s(m, "ciphertext"));
        let aad = chunk_aad(0, true, size);
        let raw = |k: &BlobKey| {
            k.cipher().decrypt(Nonce::from_slice(&chunk_nonce(&p, 0)), Payload { msg: &ct[..], aad: &aad })
        };
        // The hole is real: plain GCM opens the same bytes under both keys to different files.
        assert_eq!(raw(&ka).expect("key a opens"), unhex(s(m, "plaintext_a")));
        assert_eq!(raw(&kb).expect("key b opens"), unhex(s(m, "plaintext_b")));
        // Both indexes list the same chunk hash; only the commitment differs, so the ids do.
        let (ia, ib) = (unhex(s(m, "index_a")), unhex(s(m, "index_b")));
        assert_eq!(ia[HASH_LEN..], ib[HASH_LEN..]);
        let (id_a, id_b) = (BlobId::parse(s(m, "id_a")).expect("id"), BlobId::parse(s(m, "id_b")).expect("id"));
        assert_ne!(id_a, id_b);
        let o = BlobOpener::new(&id_a, &ka, &p, size, ia.clone()).expect("the committed key opens");
        assert_eq!(o.open_chunk(0, &ct).expect("chunk").to_vec(), unhex(s(m, "plaintext_a")));
        // The signed id is id_a: key b never opens it, and the refusal blames the BlobRef.
        let refused = BlobOpener::new(&id_a, &kb, &p, size, ia).err();
        assert_eq!(refused, Some(BlobError::KeyMismatch));
        assert_eq!(refused.map(|e| e.fault()), Some(Fault::Ref));
        // Nor can index_b pass as id_a's index.
        assert_eq!(BlobOpener::new(&id_a, &kb, &p, size, ib.clone()).err(), Some(BlobError::IdMismatch));
        // Under its own id, key b opens: that is a different signed blob.
        assert!(BlobOpener::new(&id_b, &kb, &p, size, ib).is_ok());
    }

    // ── rules ──

    #[test]
    fn s1_an_empty_file_is_one_sealed_chunk() {
        let (blob, ct) = seal(&[], key(1), prefix(1));
        assert_eq!(blob.index.chunks(), 1);
        assert_eq!(ct.len() as u64, TAG_LEN);
        assert_eq!(blob.index.as_bytes().len(), 2 * HASH_LEN);
        assert_eq!(open_all(&opener(&blob), &ct).expect("opens"), Vec::<u8>::new());
        // Two empty files never share an id.
        let (other, _) = seal(&[], key(2), prefix(2));
        assert_ne!(blob.id, other.id);
        // Nothing stands in for the one chunk.
        assert_eq!(open_all(&opener(&blob), &[]), Err(BlobError::ShortInput));
        assert_eq!(chunks_in_index(HASH_LEN), Err(BlobError::BadIndexLen));
        assert_eq!(Geometry::for_size(0).expect("empty").span(0, 0), Err(BlobError::BadRange));
    }

    #[test]
    fn s1_an_exact_multiple_ends_on_a_full_chunk() {
        let g = Geometry::for_size(2 * CHUNK_PLAIN).expect("geo");
        assert_eq!(g.chunks(), 2);
        assert_eq!(g.plain_len(1), Some(CHUNK_PLAIN));
        assert_eq!(g.plain_len(2), None);
        assert_eq!(cipher_shape(2 * CHUNK_CIPHER + TAG_LEN), Err(BlobError::BadCipherLen));
        assert_eq!(cipher_shape(2 * CHUNK_CIPHER), Ok(CipherShape { chunks: 2, stored: 2 * CHUNK_PLAIN }));
    }

    #[test]
    fn s1_sizes_past_the_cap_refuse() {
        assert!(Geometry::for_size(MAX_SIZE).is_ok());
        assert_eq!(Geometry::for_size(MAX_SIZE + 1), Err(BlobError::TooLarge));
        assert_eq!(Geometry::for_size(u64::MAX), Err(BlobError::TooLarge));
        assert_eq!(cipher_shape(u64::MAX), Err(BlobError::BadCipherLen));
        assert_eq!(cipher_shape(u64::from(MAX_CHUNKS) * CHUNK_CIPHER + TAG_LEN + 1), Err(BlobError::BadCipherLen));
        assert_eq!(chunks_in_index(MAX_INDEX_LEN), Ok(MAX_CHUNKS));
        assert_eq!(chunks_in_index(MAX_INDEX_LEN + HASH_LEN), Err(BlobError::BadIndexLen));
        let none: &[u8] = &[];
        assert_eq!(encrypt(none, MAX_SIZE + 1, |_, _| Ok(())).err(), Some(BlobError::TooLarge));
        let idx = vec![0u8; 64];
        let id = BlobId::of_index(&idx);
        assert_eq!(BlobOpener::new(&id, &key(1), &prefix(1), MAX_SIZE + 1, idx).err(), Some(BlobError::TooLarge));
    }

    #[test]
    fn s1_the_reader_refuses_an_index_for_another_id_size_key_or_prefix() {
        let data = pattern(3000);
        let (blob, ct) = seal(&data, key(3), prefix(3));
        let idx = blob.index.as_bytes().to_vec();
        let o = |id: &BlobId, k: &BlobKey, p: &NoncePrefix, size: u64, i: &[u8]| {
            BlobOpener::new(id, k, p, size, i.to_vec()).err()
        };
        let other = BlobId::of_index(&[7u8; 64]);
        assert_eq!(o(&other, &blob.key, &blob.prefix, 3000, &idx), Some(BlobError::IdMismatch));
        assert_eq!(o(&blob.id, &key(4), &blob.prefix, 3000, &idx), Some(BlobError::KeyMismatch));
        assert_eq!(o(&blob.id, &blob.key, &prefix(4), 3000, &idx), Some(BlobError::KeyMismatch));
        assert_eq!(o(&blob.id, &blob.key, &blob.prefix, CHUNK_PLAIN + 1, &idx), Some(BlobError::SizeMismatch));
        let mut flipped = idx.clone();
        flipped[40] ^= 1;
        assert_eq!(o(&blob.id, &blob.key, &blob.prefix, 3000, &flipped), Some(BlobError::IdMismatch));
        assert_eq!(o(&blob.id, &blob.key, &blob.prefix, 3000, &idx[..idx.len() - 1]), Some(BlobError::BadIndexLen));
        assert_eq!(o(&blob.id, &blob.key, &blob.prefix, 3000, &idx[..HASH_LEN]), Some(BlobError::BadIndexLen));
        // Sizes that pad to the same stored length keep index, id and commitment: only the
        // associated data, which binds the true size, catches them.
        assert_eq!(padded_len(2999), padded_len(3001));
        for lie in [2999, 3001] {
            let wrong = BlobOpener::new(&blob.id, &blob.key, &blob.prefix, lie, idx.clone()).expect("same stored length");
            assert_eq!(wrong.open_chunk(0, &ct).err(), Some(BlobError::ChunkAuth), "{lie}");
        }
        let o = opener(&blob);
        assert_eq!(o.open_chunk(0, &ct[..ct.len() - 1]).err(), Some(BlobError::BadChunkLen));
        assert_eq!(open_all(&opener(&blob), &ct).expect("honest"), data);
    }

    /// Junk from a node reads as the node's fault even when the BlobRef's size is also off:
    /// shape and id are judged before size and key.
    #[test]
    fn s1_the_node_is_judged_before_the_blobref() {
        let (blob, _) = seal(&pattern(3000), key(11), prefix(11));
        let junk = vec![9u8; 3 * HASH_LEN];
        let e = BlobOpener::new(&blob.id, &key(12), &blob.prefix, 5 * CHUNK_PLAIN, junk).err();
        assert_eq!(e, Some(BlobError::IdMismatch));
        let e = BlobOpener::new(&blob.id, &key(12), &blob.prefix, MAX_SIZE + 1, vec![1u8; 5]).err();
        assert_eq!(e, Some(BlobError::BadIndexLen));
        // The right index with a lying size and a wrong key: the size is named first.
        let e = BlobOpener::new(&blob.id, &key(12), &blob.prefix, 5 * CHUNK_PLAIN, blob.index.as_bytes().to_vec()).err();
        assert_eq!(e, Some(BlobError::SizeMismatch));
    }

    #[test]
    fn s1_author_faults_never_blame_the_node() {
        let size = 2 * CHUNK_PLAIN + 5;
        let data = pattern(size);
        let (k, p) = (key(13), prefix(13));
        // The author seals chunk 1 under another position's associated data and indexes it.
        let cipher = k.cipher();
        let geo = Geometry::for_size(size).expect("geo");
        let mut data = data;
        data.resize(geo.stored() as usize, 0);
        let mut chunks = Vec::new();
        for i in 0..3u32 {
            let lo = (u64::from(i) * CHUNK_PLAIN) as usize;
            let hi = lo + geo.plain_len(i).expect("chunk") as usize;
            let aad = chunk_aad(if i == 1 { 0 } else { i }, geo.is_last(i), size);
            chunks.push(cipher.encrypt(Nonce::from_slice(&chunk_nonce(&p, i)), Payload { msg: &data[lo..hi], aad: &aad }).expect("seal"));
        }
        let mut idx = key_commitment(&k, &p, geo.stored()).to_vec();
        chunks.iter().for_each(|c| idx.extend_from_slice(&sha256(c)));
        let id = BlobId::of_index(&idx);
        let ct: Vec<u8> = chunks.concat();
        // Every source serves the same indexed bytes, so every source fails the same way.
        for _source in 0..3 {
            let o = BlobOpener::new(&id, &k, &p, size, idx.clone()).expect("committed");
            let e = open_all(&o, &ct).expect_err("chunk 1 never opens");
            assert_eq!(e, BlobError::ChunkAuth);
            assert_eq!(e.fault(), Fault::Ref);
        }
        let ref_faults = [BlobError::KeyMismatch, BlobError::SizeMismatch, BlobError::ChunkAuth, BlobError::PadNotZero, BlobError::TooLarge, BlobError::BadHex];
        assert!(ref_faults.iter().all(|e| e.fault() == Fault::Ref));
        let node_faults = [BlobError::IdMismatch, BlobError::BadIndexLen, BlobError::ChunkHash, BlobError::ShortInput, BlobError::LongInput, BlobError::BadChunkLen, BlobError::BadCipherLen, BlobError::ResealMismatch, BlobError::Io("x".into())];
        assert!(node_faults.iter().all(|e| e.fault() == Fault::Source));
        let local = [BlobError::BadRange, BlobError::BadChunkIndex, BlobError::Seal, BlobError::Rng, BlobError::Sink("x".into())];
        assert!(local.iter().all(|e| e.fault() == Fault::Local));
    }

    /// An author-built index whose commitment is right but whose chunk hash is not: the
    /// hash check, not GCM, refuses the honest-looking chunk.
    #[test]
    fn s1_a_chunk_is_checked_against_the_index_before_it_is_decrypted() {
        let data = pattern(500);
        let (blob, ct) = seal(&data, key(5), prefix(5));
        let mut idx = blob.index.as_bytes().to_vec();
        idx[HASH_LEN] ^= 0x80;
        let id = BlobId::of_index(&idx);
        let o = BlobOpener::new(&id, &blob.key, &blob.prefix, 500, idx).expect("well formed and committed");
        assert_eq!(o.open_chunk(0, &ct).err(), Some(BlobError::ChunkHash));
        let mut seen = 0usize;
        let got = o.read_all(&ct[..], |p| {
            seen += p.len();
            Ok(())
        });
        assert_eq!(got, Err(BlobError::ChunkHash));
        assert_eq!(seen, 0, "nothing of a refused chunk reaches the sink");
    }

    /// A chunk with the right hash but sealed for another place (the author's own forgery,
    /// index rebuilt to match): its associated data refuses it.
    #[test]
    fn s1_a_chunk_sealed_for_another_position_flag_or_size_refuses() {
        let size = 2 * CHUNK_PLAIN + 5;
        let geo = Geometry::for_size(size).expect("geo");
        let mut data = pattern(size);
        data.resize(geo.stored() as usize, 0);
        let (k, p) = (key(6), prefix(6));
        let cipher = k.cipher();
        let seal_at = |i: u32, last: bool, sz: u64, nonce_i: u32| {
            let lo = (u64::from(i) * CHUNK_PLAIN) as usize;
            let hi = lo + geo.plain_len(i).expect("chunk") as usize;
            let aad = chunk_aad(nonce_i, last, sz);
            cipher.encrypt(Nonce::from_slice(&chunk_nonce(&p, nonce_i)), Payload { msg: &data[lo..hi], aad: &aad }).expect("seal")
        };
        let honest: Vec<Vec<u8>> = (0..3).map(|i| seal_at(i, i == 2, size, i)).collect();
        let forge = |chunks: &[Vec<u8>]| {
            let mut idx = key_commitment(&k, &p, geo.stored()).to_vec();
            for c in chunks {
                idx.extend_from_slice(&sha256(c));
            }
            let id = BlobId::of_index(&idx);
            BlobOpener::new(&id, &k, &p, size, idx).expect("forged index is well formed")
        };
        assert!(forge(&honest).open_chunk(2, &honest[2]).is_ok());
        // Last chunk sealed without its flag.
        let mut no_flag = honest.clone();
        no_flag[2] = seal_at(2, false, size, 2);
        assert_eq!(forge(&no_flag).open_chunk(2, &no_flag[2]).err(), Some(BlobError::ChunkAuth));
        // A middle chunk sealed as last.
        let mut early_last = honest.clone();
        early_last[1] = seal_at(1, true, size, 1);
        assert_eq!(forge(&early_last).open_chunk(1, &early_last[1]).err(), Some(BlobError::ChunkAuth));
        // A middle chunk sealed for another size.
        let mut other_size = honest.clone();
        other_size[0] = seal_at(0, false, size + 1, 0);
        assert_eq!(forge(&other_size).open_chunk(0, &other_size[0]).err(), Some(BlobError::ChunkAuth));
        // Two full chunks swapped (hashes swapped with them).
        let swapped = vec![honest[1].clone(), honest[0].clone(), honest[2].clone()];
        assert_eq!(forge(&swapped).open_chunk(0, &swapped[0]).err(), Some(BlobError::ChunkAuth));
    }

    #[test]
    fn s1_truncated_extended_or_reordered_ciphertext_refuses() {
        let size = 2 * CHUNK_PLAIN + 5;
        let data = pattern(size);
        let (blob, ct) = seal(&data, key(7), prefix(7));
        let o = opener(&blob);
        assert_eq!(open_all(&o, &ct).expect("honest"), data);
        assert_eq!(open_all(&o, &ct[..ct.len() - 1]), Err(BlobError::ShortInput));
        assert_eq!(open_all(&o, &ct[..2 * CHUNK_CIPHER as usize]), Err(BlobError::ShortInput));
        let mut longer = ct.clone();
        longer.push(0);
        assert_eq!(open_all(&o, &longer), Err(BlobError::LongInput));
        // Told one byte more, the reader keeps the same index shape, id and commitment, and a
        // middle chunk keeps its length and hash: only its associated data catches the lie.
        let wrong = BlobOpener::new(&blob.id, &blob.key, &blob.prefix, size + 1, blob.index.as_bytes().to_vec()).expect("same shape");
        assert_eq!(wrong.open_chunk(0, &ct[..CHUNK_CIPHER as usize]).err(), Some(BlobError::ChunkAuth));
        let c = CHUNK_CIPHER as usize;
        let mut swapped = ct[c..2 * c].to_vec();
        swapped.extend_from_slice(&ct[..c]);
        swapped.extend_from_slice(&ct[2 * c..]);
        assert_eq!(open_all(&o, &swapped), Err(BlobError::ChunkHash));
        // Range reads too: a short or long body for the span refuses.
        let span = o.geometry().span(5, CHUNK_PLAIN + 10).expect("span");
        let body = &ct[span.cipher_start as usize..span.cipher_end as usize];
        assert_eq!(o.read_range(5, CHUNK_PLAIN + 10, &body[..body.len() - 1], |_| Ok(())), Err(BlobError::ShortInput));
        let mut long_body = body.to_vec();
        long_body.push(1);
        assert_eq!(o.read_range(5, CHUNK_PLAIN + 10, &long_body[..], |_| Ok(())), Err(BlobError::LongInput));
    }

    #[test]
    fn s1_the_sealer_takes_exactly_the_declared_bytes() {
        let data = pattern(100);
        assert_eq!(encrypt(&data[..], 101, |_, _| Ok(())).err(), Some(BlobError::ShortInput));
        assert_eq!(encrypt(&data[..], 99, |_, _| Ok(())).err(), Some(BlobError::LongInput));
        assert_eq!(encrypt(&data[..], 100, |_, _| Err("full".into())).err(), Some(BlobError::Sink("full".into())));
        let big = pattern(CHUNK_PLAIN + 1);
        assert_eq!(encrypt(&big[..], CHUNK_PLAIN, |_, _| Ok(())).err(), Some(BlobError::LongInput));
    }

    #[test]
    fn s1_sealing_returns_the_plaintext_hash_of_the_bytes_it_sealed() {
        for size in [0, 1, 4096, CHUNK_PLAIN + 7] {
            let data = pattern(size);
            let mut ct = Vec::new();
            let blob = encrypt(&data[..], size, |_, c| {
                ct.extend_from_slice(c);
                Ok(())
            })
            .expect("seal");
            assert_eq!(blob.plain_sha256, sha256(&data), "{size}");
            assert_eq!(open_all(&opener(&blob), &ct).expect("opens"), data);
        }
    }

    #[test]
    fn s1_read_all_reports_the_plaintext_hash() {
        let data = pattern(CHUNK_PLAIN + 300);
        let (blob, ct) = seal(&data, key(14), prefix(14));
        let o = opener(&blob);
        assert_eq!(o.read_all(&ct[..], |_| Ok(())), Ok(sha256(&data)));
        // A range read never stands in for completion.
        assert_eq!(o.read_range(0, 10, &ct[..CHUNK_CIPHER as usize], |_| Ok(())), Ok(()));
    }

    #[test]
    fn s1_reseal_refuses_other_bytes_at_the_first_differing_chunk() {
        let size = 2 * CHUNK_PLAIN + 5;
        let data = pattern(size);
        let (blob, ct) = seal(&data, key(15), prefix(15));
        let o = opener(&blob);
        let mut again = Vec::new();
        let hash = o.reseal(&data[..], |_, c| {
            again.extend_from_slice(c);
            Ok(())
        });
        assert_eq!(hash, Ok(sha256(&data)));
        assert_eq!(again, ct, "honest bytes re-seal to the pinned ciphertext");
        for at in [0usize, CHUNK_PLAIN as usize + 3, size as usize - 1] {
            let mut other = data.clone();
            other[at] ^= 1;
            let mut reached = Vec::new();
            let got = o.reseal(&other[..], |i, _| {
                reached.push(i);
                Ok(())
            });
            assert_eq!(got, Err(BlobError::ResealMismatch), "{at}");
            let bad = (at as u64 / CHUNK_PLAIN) as u32;
            assert_eq!(reached, (0..bad).collect::<Vec<_>>(), "only chunks before the change reach the sink");
            assert_eq!(o.reseal_matches(&other[..]), Err(BlobError::ResealMismatch));
        }
        assert_eq!(o.reseal_matches(&data[..size as usize - 1]), Err(BlobError::ShortInput));
        let mut longer = data.clone();
        longer.push(0);
        assert_eq!(o.reseal_matches(&longer[..]), Err(BlobError::LongInput));
    }

    #[test]
    fn s1_a_reseal_of_other_bytes_never_reaches_the_sink() {
        let data = pattern(700);
        let (blob, _) = seal(&data, key(16), prefix(16));
        let o = opener(&blob);
        let replaced = pattern(701)[1..].to_vec();
        let mut sent = 0usize;
        let got = o.reseal(&replaced[..], |_, c| {
            sent += c.len();
            Ok(())
        });
        assert_eq!(got, Err(BlobError::ResealMismatch));
        assert_eq!(sent, 0, "a changed file never leaves under the old key and nonces");
    }

    /// The padding rule is one switch: a padded geometry seals zeros past the true size,
    /// binds the true size, keeps ranges inside it and refuses non-zero padding.
    #[test]
    fn s1_padding_is_zero_bound_and_checked() {
        let size = CHUNK_PLAIN + 10;
        let geo = Geometry::with_stored(size, 2 * CHUNK_PLAIN + 3).expect("padded");
        assert_eq!((geo.chunks(), geo.size(), geo.stored()), (3, size, 2 * CHUNK_PLAIN + 3));
        assert_eq!(Geometry::with_stored(size, size - 1), Err(BlobError::TooLarge));
        let data = pattern(size);
        let (k, p) = (key(17), prefix(17));
        let (blob, ct) = seal_geo(geo, &data, k, p);
        assert_eq!(ct.len() as u64, geo.cipher_len());
        assert_eq!(blob.plain_sha256, sha256(&data));
        let o = BlobOpener::with_geometry(geo, &blob.key, &blob.prefix, blob.index.clone()).expect("opens");
        assert_eq!(open_all(&o, &ct).expect("all"), data);
        assert_eq!(open_range(&o, &ct, size - 4, size).expect("tail"), data[size as usize - 4..]);
        assert_eq!(geo.span(0, size + 1), Err(BlobError::BadRange));
        assert_eq!(o.reseal_matches(&data[..]), Ok(sha256(&data)));
        // The author pads with something other than zeros: refused, as the author's fault.
        let cipher = blob.key.cipher();
        let mut chunk1 = pattern(CHUNK_PLAIN);
        chunk1[20] = 1;
        let aad = chunk_aad(1, false, size);
        let forged = cipher.encrypt(Nonce::from_slice(&chunk_nonce(&blob.prefix, 1)), Payload { msg: &chunk1[..], aad: &aad }).expect("seal");
        let mut idx = blob.index.as_bytes().to_vec();
        idx[2 * HASH_LEN..3 * HASH_LEN].copy_from_slice(&sha256(&forged));
        let o = BlobOpener::with_geometry(geo, &blob.key, &blob.prefix, BlobIndex::parse(idx).expect("index")).expect("opens");
        let e = o.open_chunk(1, &forged).err();
        assert_eq!(e, Some(BlobError::PadNotZero));
        assert_eq!(e.map(|e| e.fault()), Some(Fault::Ref));
        // A wholly padded chunk must be all zero too.
        let zero_pad = cipher.encrypt(Nonce::from_slice(&chunk_nonce(&blob.prefix, 2)), Payload { msg: &[0u8, 0, 7][..], aad: &chunk_aad(2, true, size) }).expect("seal");
        let mut idx = blob.index.as_bytes().to_vec();
        idx[3 * HASH_LEN..].copy_from_slice(&sha256(&zero_pad));
        let o = BlobOpener::with_geometry(geo, &blob.key, &blob.prefix, BlobIndex::parse(idx).expect("index")).expect("opens");
        assert_eq!(o.open_chunk(2, &zero_pad).err(), Some(BlobError::PadNotZero));
    }

    #[test]
    fn s1_kat_padme_lengths() {
        let v = vectors();
        let rows = v["padding"].as_array().expect("padding");
        assert!(rows.len() >= 40);
        for r in rows {
            let size = u(r, "size");
            assert_eq!(padded_len(size), u(r, "padded"), "{size}");
            let [pad, exact] = Geometry::accepted(size).expect("accepted");
            assert_eq!(u64::from(pad.chunks()), u(r, "chunks_padded"), "{size}");
            assert_eq!(pad.cipher_len(), u(r, "cipher_len_padded"), "{size}");
            assert_eq!(u64::from(exact.chunks()), u(r, "chunks_exact"), "{size}");
            assert_eq!(exact.cipher_len(), u(r, "cipher_len_exact"), "{size}");
        }
        assert_eq!((padded_len(0), padded_len(1), padded_len(8), padded_len(9)), (0, 1, 8, 10));
        assert_eq!(padded_len(MAX_SIZE - 1), MAX_SIZE);
        assert_eq!(padded_len(u64::MAX), u64::MAX);
    }

    /// Readers take exactly two stored lengths for a pinned size: padded or exact. The
    /// commitment names which, so no third length (and no lie about it) opens.
    #[test]
    fn s1_the_reader_accepts_padded_or_exact_and_nothing_else() {
        let size = 64 * CHUNK_PLAIN + 1;
        let data = pattern(size);
        let pad = Geometry::for_size(size).expect("pad");
        let exact = Geometry::exact(size).expect("exact");
        assert_eq!((pad.chunks(), exact.chunks()), (66, 65), "padding crosses into new chunks");
        for geo in [pad, exact] {
            let (blob, ct) = seal_geo(geo, &data, key(30), prefix(30));
            let o = BlobOpener::new(&blob.id, &blob.key, &blob.prefix, size, blob.index.as_bytes().to_vec()).expect("accepted");
            assert_eq!(o.geometry(), geo);
            assert_eq!(o.read_all(&ct[..], |_| Ok(())), Ok(sha256(&data)));
        }
        let small = 3000u64;
        let third = Geometry::with_stored(small, small + 1).expect("third length");
        let (blob, _) = seal_geo(third, &pattern(small), key(31), prefix(31));
        let e = BlobOpener::new(&blob.id, &blob.key, &blob.prefix, small, blob.index.as_bytes().to_vec()).err();
        assert_eq!(e, Some(BlobError::KeyMismatch));
        // A padded blob whose commitment claims the exact length (same chunk count) refuses.
        let geo = Geometry::for_size(small).expect("pad");
        let (blob, _) = seal_geo(geo, &pattern(small), key(32), prefix(32));
        let mut idx = blob.index.as_bytes().to_vec();
        idx[..HASH_LEN].copy_from_slice(&key_commitment(&blob.key, &blob.prefix, small));
        let id = BlobId::of_index(&idx);
        let o = BlobOpener::new(&id, &blob.key, &blob.prefix, small, idx).expect("committed to the exact length");
        assert_eq!(o.geometry(), Geometry::exact(small).expect("exact"));
        let mut ct = Vec::new();
        assert!(seal_new(geo, key(32), prefix(32), &pattern(small)[..], |_, c| {
            ct.extend_from_slice(c);
            Ok(())
        })
        .is_ok());
        assert_eq!(o.read_all(&ct[..], |_| Ok(())), Err(BlobError::ChunkHash));
    }

    /// A commitment names one stored length, and that length fixes the chunk count: an index
    /// committing to the padded length but listing the exact length's chunks opens under
    /// neither.
    #[test]
    fn s1_a_commitment_names_its_length_and_its_chunk_count() {
        let size = 64 * CHUNK_PLAIN + 1;
        let [pad, exact] = Geometry::accepted(size).expect("accepted");
        assert_eq!((pad.chunks(), exact.chunks()), (66, 65));
        let (k, p) = (key(33), prefix(33));
        for (named, listed) in [(pad, exact), (exact, pad)] {
            let mut idx = key_commitment(&k, &p, named.stored()).to_vec();
            idx.resize(HASH_LEN * (listed.chunks() as usize + 1), 7);
            let id = BlobId::of_index(&idx);
            assert_eq!(BlobOpener::new(&id, &k, &p, size, idx).err(), Some(BlobError::KeyMismatch));
        }
    }

    #[test]
    fn s1_fresh_keys_give_unrelated_ids_for_the_same_file() {
        let data = pattern(1000);
        let mut sink = |_: u32, _: &[u8]| Ok(());
        let a = encrypt(&data[..], 1000, &mut sink).expect("a");
        let b = encrypt(&data[..], 1000, &mut sink).expect("b");
        assert_ne!(a.id, b.id);
        assert_ne!(a.key.hex(), b.key.hex());
        assert_ne!(a.prefix, b.prefix);
        assert_eq!(a.plain_sha256, b.plain_sha256);
    }

    #[test]
    fn s1_secrets_and_ids_never_print() {
        let (blob, _) = seal(b"x", key(0xab), prefix(0xcd));
        let shown = format!("{blob:?} {:?} {:?}", blob.key, blob.id);
        assert!(!shown.contains("abab"), "{shown}");
        assert!(!shown.contains(&blob.id.hex()), "{shown}");
        assert_eq!(blob.key.hex().as_str(), "ab".repeat(32));
    }

    #[test]
    fn s1_ranges_open_exactly_their_bytes() {
        let size = 2 * CHUNK_PLAIN + 5;
        let data = pattern(size);
        let (blob, ct) = seal(&data, key(9), prefix(9));
        let o = opener(&blob);
        let edges = [0, 1, CHUNK_PLAIN - 1, CHUNK_PLAIN, CHUNK_PLAIN + 1, 2 * CHUNK_PLAIN, size - 1, size];
        for &a in &edges {
            for &b in &edges {
                let got = open_range(&o, &ct, a, b);
                if a < b {
                    assert_eq!(got.expect("range"), data[a as usize..b as usize], "{a}..{b}");
                } else {
                    assert_eq!(got.err(), Some(BlobError::BadRange), "{a}..{b}");
                }
            }
        }
    }

    // ── fuzz-style properties: no input panics, and every accepted input is consistent ──

    #[test]
    fn s1_prop_hex_parsers_never_panic_and_accept_only_lowercase_hex() {
        let alphabet: Vec<char> = "0123456789abcdefABCDEFgxz -\u{e9}\u{1f600}".chars().collect();
        let mut r = Rng(0x5eed_0001);
        for _ in 0..20_000 {
            let len = r.below(70) as usize;
            let s: String = (0..len).map(|_| alphabet[r.below(alphabet.len() as u64) as usize]).collect();
            let lower = s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
            let want = |n: usize| lower && s.len() == n;
            assert_eq!(BlobId::parse(&s).is_ok(), want(64), "{s:?}");
            assert_eq!(BlobKey::parse(&s).is_ok(), want(64), "{s:?}");
            assert_eq!(NoncePrefix::parse(&s).is_ok(), want(16), "{s:?}");
            assert_eq!(parse_salt(&s).is_ok(), want(32), "{s:?}");
            if let Ok(id) = BlobId::parse(&s) {
                assert_eq!(id.hex(), s);
                assert_eq!(id.as_bytes().to_vec(), hex::decode(&s).expect("hex"));
            }
            if let Ok(p) = NoncePrefix::parse(&s) {
                assert_eq!(p.hex(), s);
            }
        }
        for b in 0..=255u8 {
            let (v, ok) = nibble(b);
            let want = (b as char).to_digit(16).filter(|_| !b.is_ascii_uppercase());
            assert_eq!(ok == 1, want.is_some(), "{b}");
            if let Some(w) = want {
                assert_eq!(v as u32, w);
                assert_eq!(hex_digit(v as u8), b as char);
            }
        }
    }

    #[test]
    fn s1_prop_geometry_and_spans_never_panic_and_stay_consistent() {
        let mut r = Rng(0x5eed_0002);
        for round in 0..50_000 {
            let len = match round % 3 {
                0 => r.next(),
                1 => r.below(4 * CHUNK_CIPHER),
                _ => r.below(u64::from(MAX_CHUNKS) + 2) * CHUNK_CIPHER + r.below(40),
            };
            if let Ok(shape) = cipher_shape(len) {
                let g = Geometry::exact(shape.stored).expect("a valid shape is a valid size");
                assert_eq!(g.cipher_len(), len);
                assert_eq!(g.chunks(), shape.chunks);
            }
            let size = match round % 3 {
                0 => r.next(),
                1 => r.below(4 * CHUNK_PLAIN),
                _ => MAX_SIZE - r.below(3 * CHUNK_PLAIN),
            };
            let Ok(g) = Geometry::for_size(size) else {
                assert!(size > MAX_SIZE);
                continue;
            };
            assert!(g.chunks() >= 1 && g.chunks() <= MAX_CHUNKS);
            assert_eq!(cipher_shape(g.cipher_len()).map(|s| s.chunks), Ok(g.chunks()));
            assert!(g.stored() >= size && g.stored() <= MAX_SIZE && g.stored() - size <= size / 8 + 1);
            assert_eq!(padded_len(g.stored()), g.stored(), "Padme is a fixed point");
            if round % 3 == 1 {
                let total: u64 = (0..g.chunks()).map(|i| g.plain_len(i).expect("chunk")).sum();
                assert_eq!(total, g.stored());
            }
            let (a, b) = match round % 2 {
                0 => (r.next(), r.next()),
                _ => (r.below(size + 2), r.below(size + 2)),
            };
            match g.span(a, b) {
                Ok(sp) => {
                    assert!(a < b && b <= size);
                    assert!(sp.first <= sp.last && sp.last < g.chunks());
                    assert_eq!(sp.cipher_start, g.cipher_offset(sp.first).expect("first"));
                    assert!(sp.cipher_end <= g.cipher_len() && sp.cipher_start < sp.cipher_end);
                    assert!(sp.skip < CHUNK_PLAIN);
                    assert_eq!(sp.len, b - a);
                    let fetched_plain = sp.cipher_end - sp.cipher_start - TAG_LEN * u64::from(sp.last - sp.first + 1);
                    assert!(sp.skip + sp.len <= fetched_plain);
                }
                Err(e) => {
                    assert_eq!(e, BlobError::BadRange);
                    assert!(a >= b || b > size);
                }
            }
        }
    }

    #[test]
    fn s1_prop_random_indexes_and_chunks_never_panic_or_open() {
        let (blob, ct) = seal(&pattern(70_000), key(10), prefix(10));
        let o = opener(&blob);
        let mut r = Rng(0x5eed_0003);
        for _ in 0..3_000 {
            let len = r.below(300) as usize;
            let junk: Vec<u8> = (0..len).map(|_| r.next() as u8).collect();
            let shaped = chunks_in_index(len).is_ok();
            assert_eq!(BlobIndex::parse(junk.clone()).is_ok(), shaped);
            let id = BlobId::of_index(&junk);
            assert_eq!(BlobIndex::verify(&id, junk.clone()).is_ok(), shaped);
            let size = r.below(5 * CHUNK_PLAIN);
            let _ = BlobOpener::new(&id, &blob.key, &blob.prefix, size, junk.clone());
            let i = r.below(4) as u32;
            assert!(o.open_chunk(i, &junk).is_err());
            assert!(o.read_all(&junk[..], |_| Ok(())).is_err());
            assert!(o.reseal_matches(&junk[..]).is_err());
            let (a, b) = (r.below(80_000), r.below(80_000));
            assert!(o.read_range(a, b, &junk[..], |_| Ok(())).is_err());
        }
        // Every single-bit flip of the real ciphertext refuses, and nothing reaches the sink.
        for _ in 0..200 {
            let mut bad = ct.clone();
            let at = r.below(bad.len() as u64) as usize;
            bad[at] ^= 1 << r.below(8);
            let mut seen = 0usize;
            let got = o.read_all(&bad[..], |p| {
                seen += p.len();
                Ok(())
            });
            assert_eq!(got, Err(BlobError::ChunkHash));
            assert_eq!(seen, 0);
        }
    }

    #[test]
    fn s1_prop_round_trips_across_chunk_edges() {
        let mut r = Rng(0x5eed_0004);
        let sizes = [0, 1, 15, 16, 17, 4095, CHUNK_PLAIN - 1, CHUNK_PLAIN, CHUNK_PLAIN + 1, 2 * CHUNK_PLAIN + 3];
        for (n, &size) in sizes.iter().enumerate() {
            let data: Vec<u8> = (0..size).map(|_| r.next() as u8).collect();
            let (blob, ct) = seal(&data, key(20 + n as u8), prefix(20 + n as u8));
            assert_eq!(ct.len() as u64, Geometry::for_size(size).expect("geo").cipher_len());
            let o = opener(&blob);
            assert_eq!(open_all(&o, &ct).expect("all"), data);
            assert_eq!(o.reseal_matches(&data[..]), Ok(sha256(&data)));
            for _ in 0..8 {
                let a = r.below(size + 1);
                let b = r.below(size + 1);
                let got = open_range(&o, &ct, a.min(b), a.max(b));
                if a == b {
                    assert_eq!(got.err(), Some(BlobError::BadRange));
                } else {
                    assert_eq!(got.expect("range"), data[a.min(b) as usize..a.max(b) as usize]);
                }
            }
        }
    }
}
