//! Self-certifying message ids (HOL-SEC-300): a post minted on 0.15 or later is named
//! by a hash of its author, the context its signature binds and a nonce, so no other
//! identity can store a message under its id or take its place on another device.
//!
//! The nonce rides inside the id, and every message signature already covers the id,
//! so nothing on the wire, in a row or in the signed payload changes: a 0.14 app
//! verifies, stores and serves an m1 post as any other. The shape alone selects the
//! rule (58 chars, `m1` + lowercase hex), so a holder cannot downgrade an m1 id, and
//! every other id is legacy: judged by the delivery gates alone, first copy kept.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const PREFIX: &str = "m1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
/// Length of an m1 id: the prefix, the nonce and the tag in hex.
pub(crate) const MID1_LEN: usize = PREFIX.len() + 2 * (NONCE_LEN + TAG_LEN);

/// What an id proves about the author and context it is offered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidVerdict {
    /// An m1 id minted for exactly this author and context.
    Certified,
    /// Not m1-shaped: carries no claim, the first copy a device holds stands.
    Legacy,
    /// m1-shaped but minted for another author or context.
    Refused,
}

fn tag(author: &str, context: &str, nonce: &[u8; NONCE_LEN]) -> [u8; TAG_LEN] {
    let mut h = Sha256::new();
    h.update(b"hollow-mid1");
    for field in [author.as_bytes(), context.as_bytes(), nonce.as_slice()] {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field);
    }
    let digest = h.finalize();
    let mut out = [0u8; TAG_LEN];
    out.copy_from_slice(&digest[..TAG_LEN]);
    out
}

/// The id `author` gives a post in `context` with this nonce. Tests and the KAT only;
/// production mints through [`mint`].
pub(crate) fn mint_with_nonce(author: &str, context: &str, nonce: &[u8; NONCE_LEN]) -> String {
    format!("{PREFIX}{}{}", hex::encode(nonce), hex::encode(tag(author, context, nonce)))
}

/// A fresh id for a post by `author` (its MASTER peer id) in `context` (exactly the
/// string its signature binds: `"{sid}:{cid}"`, or the DM recipient's master).
pub(crate) fn mint(author: &str, context: &str) -> String {
    let mut nonce = [0u8; NONCE_LEN];
    if getrandom::fill(&mut nonce).is_err() {
        // Two posts under one nonce would share an id and the second would drop as a
        // duplicate, so the fallback never repeats within a process.
        use std::sync::atomic::{AtomicU32, Ordering};
        static FALLBACK: AtomicU32 = AtomicU32::new(0);
        nonce[..4].copy_from_slice(&FALLBACK.fetch_add(1, Ordering::Relaxed).to_be_bytes());
        nonce[4..].copy_from_slice(&super::frame_auth::now_ms().to_be_bytes());
    }
    mint_with_nonce(author, context, &nonce)
}

/// Whether `s` has the m1 shape, which obliges it to name its author and context.
pub(crate) fn is_mid1_shape(s: &str) -> bool {
    s.len() == MID1_LEN
        && s.starts_with(PREFIX)
        && s.as_bytes()[PREFIX.len()..].iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// What `mid` proves when offered as a post by `author` in `context`.
pub(crate) fn judge(mid: &str, author: &str, context: &str) -> MidVerdict {
    if !is_mid1_shape(mid) {
        return MidVerdict::Legacy;
    }
    let (Ok(nonce), Ok(claimed)) = (
        hex::decode(&mid[PREFIX.len()..PREFIX.len() + 2 * NONCE_LEN]),
        hex::decode(&mid[PREFIX.len() + 2 * NONCE_LEN..]),
    ) else {
        return MidVerdict::Refused;
    };
    let Ok(nonce) = <[u8; NONCE_LEN]>::try_from(nonce.as_slice()) else {
        return MidVerdict::Refused;
    };
    if bool::from(tag(author, context, &nonce).ct_eq(claimed.as_slice())) {
        MidVerdict::Certified
    } else {
        MidVerdict::Refused
    }
}

/// Whether `mid` is an m1 id minted for `author` in `context`.
pub(crate) fn certifies(mid: &str, author: &str, context: &str) -> bool {
    judge(mid, author, context) == MidVerdict::Certified
}

/// Whether `mid` is m1-shaped but names another author or context. Legacy ids pass.
pub(crate) fn refused(mid: &str, author: &str, context: &str) -> bool {
    judge(mid, author, context) == MidVerdict::Refused
}

/// The (author, context) of a DM row in our conversation with `peer`. Saved messages
/// (`peer` is us) come out (us, us) whatever `is_mine` says, as a sibling's echo files
/// them unmine.
pub(crate) fn dm_row_claim<'a>(is_mine: bool, local_master: &'a str, peer: &'a str) -> (&'a str, &'a str) {
    if is_mine { (local_master, peer) } else { (peer, local_master) }
}

/// Whether a signed `msg_type` is posted only by the author of its id (posts, edits,
/// cards). Deletions are signed by whoever deletes, a moderator too.
pub(crate) fn binds_author(msg_type: &str) -> bool {
    matches!(msg_type, "ch" | "dm")
}

/// Whether a live post must not make a NEW row under its legacy id at `receiver` (our
/// master): once 0.14 interop ends, legacy ids arrive only by catch-up, which takes
/// them as backfill. `held` = a row under the id is already ours (its changes still land).
pub(crate) fn live_legacy_held_back(mid: Option<&str>, receiver: &str, held: impl FnOnce() -> bool) -> bool {
    mid.is_some_and(|m| !is_mid1_shape(m))
        // 0.14-interop
        && !super::legacy_014::legacy_mid_live_ok(receiver)
        && !held()
}

/// What a live legacy post held back asks again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum CatchUp {
    Channel { sid: String, cid: String },
    /// The conversation of this sending device.
    Dm { device: String },
}

/// A scope is asked again at most once a minute, however many posts it held back.
const CATCH_UP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Default)]
struct Queued {
    pending: bool,
    fired: Option<std::time::Instant>,
}

/// Held-back scopes per receiver: one entry per channel we hold state for or device we
/// hold a session with, so it grows only with our own scopes.
static CATCH_UPS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(String, CatchUp), Queued>>> =
    std::sync::LazyLock::new(Default::default);

/// Ask `scope` again at `receiver`'s next tick (or once its minute is up).
pub(crate) fn queue_catch_up(receiver: &str, scope: CatchUp) {
    let mut q = CATCH_UPS.lock().unwrap_or_else(|p| p.into_inner());
    q.entry((receiver.to_string(), scope)).or_default().pending = true;
}

/// A due scope whose ask could not start yet (another in flight, none online): it is
/// tried again in a couple of seconds, not a minute.
pub(crate) fn retry_catch_up(receiver: &str, scope: CatchUp, now: std::time::Instant) {
    const RETRY: std::time::Duration = std::time::Duration::from_secs(2);
    let mut q = CATCH_UPS.lock().unwrap_or_else(|p| p.into_inner());
    let e = q.entry((receiver.to_string(), scope)).or_default();
    e.pending = true;
    e.fired = now.checked_sub(CATCH_UP_EVERY - RETRY);
}

/// The scopes `receiver` should ask again now.
pub(crate) fn due_catch_ups(receiver: &str, now: std::time::Instant) -> Vec<CatchUp> {
    let mut q = CATCH_UPS.lock().unwrap_or_else(|p| p.into_inner());
    let mut due = Vec::new();
    q.retain(|(r, scope), e| {
        if r != receiver {
            return true;
        }
        let ready = e.fired.is_none_or(|f| now.duration_since(f) >= CATCH_UP_EVERY);
        if e.pending && ready {
            e.pending = false;
            e.fired = Some(now);
            due.push(scope.clone());
        }
        e.pending || e.fired.is_some_and(|f| now.duration_since(f) < CATCH_UP_EVERY)
    });
    due
}

/// A server as the sweep sees it: the channels we may read and every identity that was
/// ever a member (a post's author may have left since).
#[derive(Clone, Debug, Default)]
pub(crate) struct SweepScope {
    pub channels: Vec<String>,
    pub authors: Vec<String>,
}

/// Hashes one sweep may spend finding where swept ids belong: a squatter's flood on an old
/// build must not hold a start for long. Past it only a squat's own channel is tried.
pub(crate) const NAMED_HASH_BUDGET: usize = 1 << 20;

/// The readable channel of `sid` whose post `mid` names, if any: a squat may copy an id
/// into another channel than the real post's, and only that channel can give it back. The
/// squat's own channel is tried first, then the rest while `budget` lasts.
pub(crate) fn named_channel(mid: &str, sid: &str, own: &str, scope: &SweepScope, budget: &mut usize) -> Option<String> {
    let own_first = scope.channels.iter().filter(|c| c.as_str() == own).chain(scope.channels.iter().filter(|c| c.as_str() != own));
    for (i, cid) in own_first.enumerate() {
        let context = format!("{sid}:{cid}");
        for author in &scope.authors {
            if i > 0 {
                if *budget == 0 {
                    return None;
                }
                *budget -= 1;
            }
            if certifies(mid, author, &context) {
                return Some(cid.clone());
            }
        }
    }
    None
}

/// The one-shot upgrade sweep of this database (HOL-SEC-300): rows a 0.14 build kept
/// under an m1 id that does not name their author go, and the scope each id names is
/// asked again (`scopes`: our servers, by id). File bytes are erased only once the
/// removal committed, so a crash leaves orphan ciphertext for the boot sweep, never a
/// card without its bytes.
pub(crate) fn sweep_once(store: &crate::storage::MessageStore, local_master: &str, scopes: &std::collections::HashMap<String, SweepScope>) {
    if store.mid1_swept() {
        return;
    }
    let mut budget = NAMED_HASH_BUDGET;
    let mut named = |sid: &str, own: &str, mid: &str| scopes.get(sid).and_then(|scope| named_channel(mid, sid, own, scope, &mut budget));
    match store.mid1_sweep(local_master, super::frame_auth::now_ms(), &mut named) {
        Ok(swept) => {
            for path in &swept.file_paths {
                let _ = super::at_rest::remove(std::path::Path::new(path));
            }
            if swept.channel_rows + swept.dm_rows + swept.file_cards > 0 {
                hollow_log!(
                    "[HOLLOW-SECURITY] Removed {} channel and {} DM rows and {} file cards held under message ids that name another author",
                    swept.channel_rows, swept.dm_rows, swept.file_cards,
                );
            }
        }
        Err(e) => hollow_log!("[HOLLOW-STORAGE] The message id sweep waits for the next start: {e}"),
    }
}

/// Refused copies of held ids, logged once each while they stay in a 256-entry window:
/// the ids are a sender's choice, so nothing here grows with them.
struct RefusedLog {
    total: u64,
    recent: std::collections::VecDeque<String>,
}

const REFUSED_LOG_WINDOW: usize = 256;

static REFUSED_LOG: std::sync::Mutex<RefusedLog> =
    std::sync::Mutex::new(RefusedLog { total: 0, recent: std::collections::VecDeque::new() });

/// Count a copy of `mid` in `scope` this device refused, and log it unless logged lately.
pub(crate) fn note_refused_copy(scope: &str, mid: &str, why: &str) {
    let key = format!("{scope}/{mid}");
    let mut log = REFUSED_LOG.lock().unwrap_or_else(|p| p.into_inner());
    log.total += 1;
    if let Some(at) = log.recent.iter().position(|k| *k == key) {
        if let Some(k) = log.recent.remove(at) {
            log.recent.push_back(k);
        }
        return;
    }
    if log.recent.len() >= REFUSED_LOG_WINDOW {
        log.recent.pop_front();
    }
    log.recent.push_back(key);
    let total = log.total;
    drop(log);
    hollow_log!("[HOLLOW-SECURITY] Refused a copy of message {mid} in {scope}: {why} ({total} refused so far)");
}

#[cfg(test)]
fn refused_log_state() -> (u64, usize) {
    let log = REFUSED_LOG.lock().unwrap_or_else(|p| p.into_inner());
    (log.total, log.recent.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "12D3KooWAuthorAuthorAuthorAuthorAuthorAuthorAuthorAu";
    const B: &str = "12D3KooWOtherOtherOtherOtherOtherOtherOtherOtherOthe";

    /// The vectors the Dart side reads too (`test/mid1_vectors.json`).
    fn vectors() -> Vec<(String, String, [u8; 12], String)> {
        let raw = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/mid1_vectors.json"),
        )
        .expect("read mid1_vectors.json");
        let doc: serde_json::Value = serde_json::from_str(&raw).expect("parse mid1_vectors.json");
        doc["vectors"]
            .as_array()
            .expect("vectors")
            .iter()
            .map(|v| {
                let nonce: [u8; 12] = hex::decode(v["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
                (
                    v["author"].as_str().unwrap().to_string(),
                    v["context"].as_str().unwrap().to_string(),
                    nonce,
                    v["mid"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn mid1_vectors_are_pinned() {
        let vs = vectors();
        assert_eq!(vs.len(), 3, "channel, DM and self-DM vectors");
        for (author, context, nonce, mid) in vs {
            assert_eq!(mint_with_nonce(&author, &context, &nonce), mid, "{author} in {context}");
            assert_eq!(mid.len(), MID1_LEN);
            assert_eq!(judge(&mid, &author, &context), MidVerdict::Certified);
        }
    }

    #[test]
    fn a_minted_id_certifies_for_its_author_and_context_only() {
        let ch = mint(A, "srv:chan");
        assert!(certifies(&ch, A, "srv:chan"));
        assert_eq!(judge(&ch, B, "srv:chan"), MidVerdict::Refused, "other author");
        assert_eq!(judge(&ch, A, "srv:other"), MidVerdict::Refused, "other channel");
        assert_eq!(judge(&ch, A, B), MidVerdict::Refused, "a channel id as a DM");
        let dm = mint(A, B);
        assert!(certifies(&dm, A, B));
        assert_eq!(judge(&dm, B, A), MidVerdict::Refused, "the reversed DM pair");
        assert_eq!(judge(&dm, A, "srv:chan"), MidVerdict::Refused, "a DM id in a channel");
        let saved = mint(A, A);
        assert!(certifies(&saved, A, A));
        assert_eq!(judge(&saved, A, B), MidVerdict::Refused, "a saved message id to a friend");
        assert_ne!(mint(A, B), mint(A, B), "fresh nonce per mint");
    }

    #[test]
    fn every_bit_of_the_tag_and_nonce_matters() {
        let mid = mint(A, "s:c");
        for i in PREFIX.len()..mid.len() {
            let mut b = mid.clone().into_bytes();
            b[i] = if b[i] == b'0' { b'1' } else { b'0' };
            let flipped = String::from_utf8(b).unwrap();
            assert_eq!(judge(&flipped, A, "s:c"), MidVerdict::Refused, "char {i}");
        }
    }

    #[test]
    fn shape_decides_the_rule() {
        let mid = mint(A, "s:c");
        assert_eq!(judge(&mid[..57], A, "s:c"), MidVerdict::Legacy, "57 chars");
        assert_eq!(judge(&format!("{mid}0"), A, "s:c"), MidVerdict::Legacy, "59 chars");
        assert_eq!(judge(&mid.to_uppercase().replacen("M1", "m1", 1), A, "s:c"), MidVerdict::Legacy, "uppercase hex");
        assert_eq!(judge(&format!("m2{}", &mid[2..]), A, "s:c"), MidVerdict::Legacy, "another version");
        assert_eq!(judge("0123456789abcdef0123456789abcdef", A, "s:c"), MidVerdict::Legacy, "32-hex legacy");
        assert_eq!(judge(&format!("m1{}", "0".repeat(56)), A, "s:c"), MidVerdict::Refused, "m1 junk");
        assert!(!refused("0123456789abcdef0123456789abcdef", A, "s:c"));
        assert!(crate::node::crypto_handler::is_signed_id_shape(&mid), "fits the signed slot");
    }

    #[test]
    fn dm_claims_follow_the_direction() {
        assert_eq!(dm_row_claim(true, A, B), (A, B));
        assert_eq!(dm_row_claim(false, A, B), (B, A));
        assert_eq!(dm_row_claim(false, A, A), (A, A), "saved messages filed unmine");
        assert!(binds_author("ch") && binds_author("dm"));
        assert!(!binds_author("ch-delete") && !binds_author("dm-delete"));
    }

    #[test]
    fn a_burst_of_held_back_posts_queues_one_catch_up_a_minute() {
        let receiver = "s300-burst-receiver";
        let t0 = std::time::Instant::now();
        let scope = CatchUp::Channel { sid: "s".into(), cid: "c".into() };
        for _ in 0..50 {
            queue_catch_up(receiver, scope.clone());
        }
        assert_eq!(due_catch_ups(receiver, t0), vec![scope.clone()], "fifty posts, one ask");
        assert!(due_catch_ups(receiver, t0).is_empty());
        queue_catch_up(receiver, scope.clone());
        assert!(due_catch_ups(receiver, t0 + std::time::Duration::from_secs(30)).is_empty(), "within the minute");
        assert_eq!(due_catch_ups(receiver, t0 + CATCH_UP_EVERY), vec![scope], "then once more");
        assert!(due_catch_ups(receiver, t0 + 3 * CATCH_UP_EVERY).is_empty());
        assert!(CATCH_UPS.lock().unwrap().keys().all(|(r, _)| r != receiver), "spent entries drop");
    }

    #[test]
    fn legacy_ids_are_held_back_only_once_interop_ends() {
        let r = "s300-cutover-receiver";
        let legacy = Some("0123456789abcdef0123456789abcdef");
        assert!(!live_legacy_held_back(legacy, r, || false), "0.15 still takes 0.14 posts live");
        super::super::legacy_014::end_legacy_live_for(r, true);
        assert!(live_legacy_held_back(legacy, r, || false));
        assert!(!live_legacy_held_back(legacy, r, || true), "changes to a held legacy row still land");
        assert!(!live_legacy_held_back(Some(&mint(A, "s:c")), r, || false), "m1 posts unaffected");
        super::super::legacy_014::end_legacy_live_for(r, false);
    }

    #[test]
    fn refused_copy_logging_is_bounded() {
        let (before, _) = refused_log_state();
        for i in 0..10_000 {
            note_refused_copy("srv/chan", &format!("{i:032x}"), "test");
        }
        let (after, window) = refused_log_state();
        assert!(after - before >= 10_000);
        assert_eq!(window, REFUSED_LOG_WINDOW);
    }
}
