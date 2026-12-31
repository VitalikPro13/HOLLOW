//! DM catch-up (#90, HOL-SEC-247): the friend and sibling responders, the landing of
//! their pages, and the asks that compare a conversation's changes.
//!
//! A routine ask carries, beside its row gap digest, a CHANGE digest of the rows the
//! asker holds (`storage::messages::dm_change_keys`). The responder serves the rows of
//! each day that differs in BOTH directions (the asker is a party to every row), paged by
//! a (timestamp, message id) cursor, and echoes its entries for those days with the
//! ask's nonce; gap rows page the same way. A not-ready copy parks its change part until
//! its keys are fresh. The asker lands every change under its own proof, settles a day a
//! page applied nothing for, and continues a cut page one continuation at a time.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use super::crypto_handler::{self, check_backfill_signature, BackfillSig, PkCache};
use super::dm_history::{self, AskKind, Asked, Counted};
use super::dm_change_asks::{Book, BookAt, DmChangeAsks, DmSent, Due, Heard, ParkedAnswer, ParkedAsk, Part, DM_PAGES_PER_ASK, DM_SIBLING_COMPARE_MAX, REFS_PER_ASK, REFS_READ_MAX};
use super::types::*;
use super::{file_handler, message_ops};
use crate::storage::messages::{StampLimit, StoredMessage, CHANGE_PAGE_ROWS, CHANGE_SCAN_MAX, DM_GAP_PAGE_ROWS};
use crate::storage::MessageStore;

/// What a sibling ask names a conversation it wants nothing more of.
const NOTHING_NEWER: i64 = i64::MAX;

/// A change-only ask starts its change compare here: before every row.
fn chain_start() -> RowCursor {
    RowCursor { ts: i64::MIN, mid: String::new() }
}

fn cursor_of(ts: i64, mid: Option<&str>) -> RowCursor {
    RowCursor { ts, mid: mid.unwrap_or_default().to_string() }
}

/// A cursor names a row we could hold: an empty id (the chain start) or a signed id's
/// shape. Any other compares nothing.
fn cursor_ok(c: Option<&RowCursor>) -> bool {
    c.is_none_or(|c| c.mid.is_empty() || crypto_handler::is_signed_id_shape(&c.mid))
}

// ── Asks ────────────────────────────────────────────────────────────────────
//
// Every store read of an ask runs before or after its book steps, never inside one
// (review F2): the book is process-global, and the event loop takes it too.

/// Our change digest of a conversation, read before the book is touched.
enum OurChanges {
    /// Blocked (review N3) or nothing to compare: no change part.
    Skip,
    /// Keys not fresh: the change part is parked (review B1).
    NotReady,
    Ready(GapDigest),
}

fn read_our_changes(store: &MessageStore, convo: &str) -> OurChanges {
    if super::blocklist::is_blocked(convo) {
        return OurChanges::Skip;
    }
    if !store.dm_change_keys_ready(convo) {
        return OurChanges::NotReady;
    }
    match store.dm_change_ask(convo, super::types::now_ms()).ok().flatten() {
        Some(ours) => OurChanges::Ready(ours),
        None => OurChanges::Skip,
    }
}

/// The ROUTINE catch-up ask of `convo` to `device`: our anchor and gap digest, and the
/// change digest when the conversation holds a keyed row and is not blocked. A copy
/// whose keys are not fresh sends none and parks a change-only ask for when they are
/// (review B1). What was sent is recorded under a fresh nonce.
pub(crate) fn dm_sync_request(store: &MessageStore, asks: &mut impl Book, device: &str, convo: &str, multi_device: bool, now: Instant) -> Option<HavenMessage> {
    // 0.15.1: a conversation we hold nothing of comes newest first; with the asked-set
    // full it goes the old way.
    if !store.dm_holds_any(convo) && store.dm_hole(convo).is_none() {
        let tail = asks.with(|a| {
            let nonce = a.next_nonce();
            let asked = Asked { device: device.to_string(), convo: convo.to_string(), kind: AskKind::Tail, since: -1, cursor: None, at: now };
            if !a.history.record(nonce, asked) {
                return None;
            }
            a.grant_pages(device, DM_PAGES_PER_ASK, now);
            Some(dm_history::friend_desc_ask(-1, None, dm_history::TAIL_LIMIT, nonce))
        });
        if tail.is_some() {
            return tail;
        }
    }
    let (since, gap) = store.dm_sync_anchor(convo, multi_device);
    // Once a session per device, the whole conversation while the HOL-SEC-300 sweep waits
    // for a post: a DM page names no ids, and a squat's date says nothing of the real one's.
    let since = if store.take_mid_reask("dm", convo, "", device, super::types::now_ms()).is_some() { 0 } else { since };
    // A2: what we hold of the stretch the responder's first page counts as `total`.
    let held = store.dm_rows_from(convo, if multi_device { since + 1 } else { since }, (!multi_device).then_some(false));
    let count = |asks: &mut DmChangeAsks, nonce: u64| {
        asks.history.count(nonce, Counted { device: device.to_string(), convo: convo.to_string(), since, held, strict: multi_device, sibling: false, at: now });
    };
    if !store.dm_has_keyed_row(convo) {
        return Some(asks.with(|asks| {
            asks.grant_pages(device, DM_PAGES_PER_ASK, now);
            let nonce = asks.next_nonce();
            count(asks, nonce);
            HavenMessage::DmSyncRequest {
                since_timestamp: since, both_directions: multi_device, gap, changes: None, changes_after: None, gap_after: None, ask: Some(nonce),
                newest_first: false, limit: None, until: None, until_mid: None,
                refs: Vec::new(),
            }
        }));
    }
    let ours = read_our_changes(store, convo);
    let lacking = posts_without_ref(store, Some(convo));
    Some(asks.with(|asks| {
        let refs = asks.refs_to_ask(device, lacking, now);
        asks.grant_pages(device, DM_PAGES_PER_ASK, now);
        let nonce = asks.next_nonce();
        count(asks, nonce);
        let mut rec = DmSent::new(nonce, false, multi_device, now);
        let gap_sent = gap.clone().map(|mut sent| {
            asks.apply_settled(device, convo, Part::Gap, &mut sent, gap.as_ref().expect("mapped"), now);
            sent
        });
        rec.our_gap = gap;
        rec.sent_gap = gap_sent.clone();
        let changes = change_digest_to_send(asks, ours, device, convo, multi_device, false, now);
        if let Some((ours, sent)) = &changes {
            rec.our_changes = Some(ours.clone());
            rec.sent_changes = Some(sent.clone());
        }
        asks.record(device, convo, rec);
        HavenMessage::DmSyncRequest {
            since_timestamp: since,
            both_directions: multi_device,
            gap: gap_sent,
            changes: changes.map(|(_, sent)| Box::new(sent)),
            changes_after: None,
            gap_after: None,
            ask: Some(nonce),
            newest_first: false,
            limit: None,
            until: None,
            until_mid: None,
            refs,
        }
    }))
}

/// The message ids of the large posts held here without the storage-node ref their author
/// pinned, that a device could give us: our own devices any (a friend's word included, which
/// theirs replaces), the friend `partner` only for our own posts to them, until they handed one
/// back that names our node (one that does not is never tried: they may have a better one).
/// Whether we count the device is judged when its answer lands, not here: a sibling just met is
/// asked before its roster reaches us.
fn posts_without_ref(store: &MessageStore, partner: Option<&str>) -> Vec<String> {
    let lacking = match store.dm_posts_without_ref(super::file_transfer::DEFAULT_MAX_FILE_SIZE, REFS_READ_MAX) {
        Ok(lacking) => lacking,
        Err(e) => {
            hollow_log!("[HOLLOW-SYNC] Posts without their storage node ref not read: {e}");
            return Vec::new();
        }
    };
    let mut ours: Option<Option<String>> = None;
    let mut led_elsewhere = |m: &crate::storage::messages::MissingRef| {
        let ours = ours.get_or_insert_with(|| super::node_offer::own_node(store, &m.author).and_then(|n| n.node_id()));
        ours.as_deref().is_some_and(|id| !super::blob_ref::held_names_node(store, &m.fid, id))
    };
    lacking
        .into_iter()
        .filter(|m| !super::blocklist::is_blocked(&m.convo))
        .filter(|m| partner.is_none_or(|p| m.mine && m.convo == p && !m.lent_failed && (!m.lent || led_elsewhere(m))))
        .map(|m| m.mid)
        .collect()
}

/// [`dm_sync_request`] on a blocking thread: its digests are store scans the event loop
/// never runs (review F2). `None` when the store does not open.
pub(crate) async fn dm_sync_request_off_loop(db_path: &str, db_passphrase: &str, device: &str, convo: &str, multi_device: bool) -> Option<HavenMessage> {
    let (path, pass, device, convo) = (db_path.to_string(), db_passphrase.to_string(), device.to_string(), convo.to_string());
    tokio::task::spawn_blocking(move || {
        let store = MessageStore::lease(&path, &pass).ok()?;
        dm_sync_request(&store, &mut BookAt(&path), &device, &convo, multi_device, Instant::now())
    })
    .await
    .ok()
    .flatten()
}

/// Our change digest of `convo` for `device` (true, as sent) from what
/// [`read_our_changes`] read; a not-ready one parks its change-only ask.
#[allow(clippy::too_many_arguments)]
fn change_digest_to_send(asks: &mut DmChangeAsks, ours: OurChanges, device: &str, convo: &str, both: bool, sibling: bool, now: Instant) -> Option<(GapDigest, GapDigest)> {
    match ours {
        OurChanges::Skip => None,
        OurChanges::NotReady => {
            asks.park_ask(device, convo, ParkedAsk { both, sibling, at: now });
            None
        }
        OurChanges::Ready(ours) => {
            let mut sent = ours.clone();
            asks.apply_settled(device, convo, Part::Change, &mut sent, &ours, now);
            Some((ours, sent))
        }
    }
}

/// The NEXT page of a paged friend answer: no digest, cursor or nonce, nothing recorded
/// (review S3a).
pub(crate) fn dm_next_page_request(since: i64, both: bool) -> HavenMessage {
    HavenMessage::DmSyncRequest {
        since_timestamp: since, both_directions: both, gap: None, changes: None, changes_after: None, gap_after: None, ask: None,
        newest_first: false, limit: None, until: None, until_mid: None,
        refs: Vec::new(),
    }
}

/// The sibling backfill ask: every held conversation's anchor and gap digest, and the
/// change digests of the next [`DM_SIBLING_COMPARE_MAX`] keyed conversations in a
/// rotation (review S4a). One nonce; a record per conversation.
pub(crate) fn dm_sibling_sync_request(store: &MessageStore, asks: &mut impl Book, device: &str, now: Instant) -> HavenMessage {
    let convos = store.get_dm_peer_ids();
    let mut per_convo_since: Vec<(String, i64)> = Vec::with_capacity(convos.len());
    let mut gaps: HashMap<String, GapDigest> = HashMap::new();
    let mut keyed: Vec<(String, Option<GapDigest>)> = Vec::new();
    for convo in &convos {
        let (since, gap) = store.dm_sync_anchor(convo, true);
        per_convo_since.push((convo.clone(), since));
        if !store.dm_has_keyed_row(convo) {
            if let Some(gap) = gap {
                gaps.insert(convo.clone(), gap);
            }
            continue;
        }
        keyed.push((convo.clone(), gap));
    }
    let names: Vec<String> = keyed.iter().map(|(c, _)| c.clone()).collect();
    // A2: what we hold of each named stretch, as the sibling counts its `total`.
    let lacking = posts_without_ref(store, None);
    let counts: Vec<(String, i64, u32)> = per_convo_since.iter().map(|(c, since)| (c.clone(), *since, store.dm_rows_from(c, since + 1, None))).collect();
    let (nonce, compared, tails, refs) = asks.with(|asks| {
        let refs = asks.refs_to_ask(device, lacking, now);
        asks.grant_sibling(device, now);
        let nonce = asks.next_nonce();
        // 0.15.1: every conversation we hold nothing of comes as its newest page.
        let named: HashSet<String> = convos.iter().cloned().collect();
        let tails = asks.history.record(nonce, Asked {
            device: device.to_string(), convo: String::new(), kind: AskKind::TailAll { named, seen: HashSet::new() }, since: -1, cursor: None, at: now,
        });
        for (convo, since, held) in counts {
            asks.history.count(nonce, Counted { device: device.to_string(), convo, since, held, strict: true, sibling: true, at: now });
        }
        (nonce, asks.rotate(&names, DM_SIBLING_COMPARE_MAX), tails, refs)
    });
    let ours: Vec<(String, OurChanges)> = compared.into_iter().map(|c| {
        let o = read_our_changes(store, &c);
        (c, o)
    }).collect();
    let changes = asks.with(|asks| {
        let mut records: HashMap<String, DmSent> = HashMap::new();
        for (convo, gap) in keyed {
            let mut rec = DmSent::new(nonce, true, true, now);
            if let Some(true_gap) = gap {
                let mut sent = true_gap.clone();
                asks.apply_settled(device, &convo, Part::Gap, &mut sent, &true_gap, now);
                gaps.insert(convo.clone(), sent.clone());
                rec.sent_gap = Some(sent);
                rec.our_gap = Some(true_gap);
            }
            records.insert(convo, rec);
        }
        let mut changes: HashMap<String, GapDigest> = HashMap::new();
        for (convo, o) in ours {
            if let Some((ours, sent)) = change_digest_to_send(asks, o, device, &convo, true, true, now)
                && let Some(rec) = records.get_mut(&convo)
            {
                rec.our_changes = Some(ours);
                rec.sent_changes = Some(sent.clone());
                changes.insert(convo, sent);
            }
        }
        for (convo, rec) in records {
            asks.record(device, &convo, rec);
        }
        changes
    });
    HavenMessage::DmSiblingSyncRequest {
        per_convo_since, gaps, changes, changes_after: HashMap::new(), gap_after: HashMap::new(), ask: Some(nonce),
        tails, limit: tails.then_some(dm_history::TAIL_LIMIT), desc: HashMap::new(), refs,
    }
}

/// A sibling continuation names every held conversation past its end: it serves only
/// its cursor parts, and the responder serves a conversation an ask leaves out from 0.
fn sibling_continuation_base(store: &MessageStore) -> Vec<(String, i64)> {
    store.get_dm_peer_ids().into_iter().map(|c| (c, NOTHING_NEWER)).collect()
}

/// The change-only asks our parked change parts now send (review B1): each a chain's
/// start, cursor before every row, no since or gap rows.
pub(crate) fn ready_asks(store: &MessageStore, asks: &mut impl Book, now: Instant) -> Vec<(String, HavenMessage)> {
    let (_, convos) = asks.with(|asks| asks.parked_convos(now));
    if convos.is_empty() {
        return Vec::new();
    }
    let ready: HashSet<String> = convos.into_iter().filter(|c| store.dm_change_keys_ready(c)).collect();
    let ours: HashMap<String, GapDigest> = ready
        .iter()
        .filter(|c| !super::blocklist::is_blocked(c))
        .filter_map(|c| store.dm_change_ask(c, super::types::now_ms()).ok().flatten().map(|d| (c.clone(), d)))
        .collect();
    let base = if ours.is_empty() { Vec::new() } else { sibling_continuation_base(store) };
    let built = asks.with(|asks| {
        let mut is_ready = |c: &str| ready.contains(c);
        let parked = asks.take_ready_asks(&mut is_ready, now);
        let mut built = Vec::new();
        // One sibling ask per device carries up to DM_SIBLING_COMPARE_MAX conversations:
        // each ask names every held conversation (`base`), so one per conversation costs
        // the square of their count.
        let mut sibling_ask: HashMap<String, (u64, usize)> = HashMap::new();
        for (device, convo, p) in parked {
            if super::blocklist::is_blocked(&convo) || !asks.change_only_allowed(&device, &convo, now) {
                continue;
            }
            let Some(ours) = ours.get(&convo).cloned() else { continue };
            let mut sent = ours.clone();
            asks.apply_settled(&device, &convo, Part::Change, &mut sent, &ours, now);
            let joins = p.sibling && sibling_ask.get(&device).is_some_and(|(_, n)| *n < DM_SIBLING_COMPARE_MAX);
            let nonce = if joins {
                let entry = sibling_ask.get_mut(&device).expect("checked above");
                entry.1 += 1;
                entry.0
            } else {
                let nonce = asks.next_nonce();
                if p.sibling {
                    sibling_ask.insert(device.clone(), (nonce, 1));
                }
                nonce
            };
            let mut rec = asks.record_of(&device, &convo).cloned().filter(|r| r.sibling == p.sibling).unwrap_or_else(|| DmSent::new(nonce, p.sibling, p.both, now));
            rec.prev_nonce = Some(rec.nonce).filter(|n| *n != nonce);
            rec.nonce = nonce;
            rec.at = now;
            rec.our_changes = Some(ours);
            rec.sent_changes = Some(sent.clone());
            rec.changes_after = None;
            rec.echoed.1 = false;
            asks.record(&device, &convo, rec);
            if p.sibling {
                asks.grant_sibling(&device, now);
            } else {
                asks.grant_pages(&device, DM_PAGES_PER_ASK, now);
            }
            built.push((device, convo, p, sent, nonce));
        }
        built
    });
    let mut out: Vec<(String, HavenMessage)> = Vec::new();
    for (device, convo, p, sent, nonce) in built {
        if p.sibling {
            let joined = out.iter_mut().find_map(|(d, msg)| match msg {
                HavenMessage::DmSiblingSyncRequest { changes, changes_after, ask, .. } if *d == device && *ask == Some(nonce) => Some((changes, changes_after)),
                _ => None,
            });
            if let Some((changes, changes_after)) = joined {
                changes_after.insert(convo.clone(), chain_start());
                changes.insert(convo, sent);
                continue;
            }
        }
        let msg = if p.sibling {
            HavenMessage::DmSiblingSyncRequest {
                per_convo_since: base.clone(),
                gaps: HashMap::new(),
                changes: HashMap::from([(convo.clone(), sent)]),
                changes_after: HashMap::from([(convo, chain_start())]),
                gap_after: HashMap::new(),
                ask: Some(nonce),
                tails: false, limit: None, desc: HashMap::new(),
                refs: Vec::new(),
            }
        } else {
            HavenMessage::DmSyncRequest {
                since_timestamp: NOTHING_NEWER, both_directions: p.both, gap: None,
                changes: Some(Box::new(sent)), changes_after: Some(Box::new(chain_start())), gap_after: None, ask: Some(nonce),
                newest_first: false, limit: None, until: None, until_mid: None,
                refs: Vec::new(),
            }
        };
        out.push((device, msg));
    }
    out
}

/// The continuations due now, each recorded under a fresh nonce: they repeat the
/// digests SENT with the ask they continue (so a settled day stays settled, review N6),
/// serve no since rows and never ask back.
pub(crate) fn due_continuations(store: &MessageStore, asks: &mut impl Book, now: Instant) -> Vec<(String, HavenMessage)> {
    let due: Vec<(Due, u64)> = asks.with(|asks| {
        let due = asks.due_continuations(now);
        due.into_iter()
            .map(|d| {
                let nonce = asks.next_nonce();
                if d.sibling {
                    asks.grant_sibling(&d.device, now);
                } else {
                    asks.grant_pages(&d.device, DM_PAGES_PER_ASK, now);
                }
                for c in &d.convos {
                    let mut rec = DmSent::new(nonce, d.sibling, d.both, now);
                    rec.sent_gap = c.gap.as_ref().map(|(g, _)| g.clone());
                    rec.our_gap = c.gap.as_ref().and(c.our_gap.clone());
                    rec.sent_changes = c.changes.as_ref().map(|(g, _)| g.clone());
                    rec.our_changes = c.changes.as_ref().and(c.our_changes.clone());
                    asks.record(&d.device, &c.convo, rec);
                }
                (d, nonce)
            })
            .collect()
    });
    let base = if due.iter().any(|(d, _)| d.sibling) { sibling_continuation_base(store) } else { Vec::new() };
    let mut out = Vec::new();
    for (d, nonce) in due {
        let msg = if d.sibling {
            HavenMessage::DmSiblingSyncRequest {
                per_convo_since: base.clone(),
                gaps: d.convos.iter().filter_map(|c| c.gap.as_ref().map(|(g, _)| (c.convo.clone(), g.clone()))).collect(),
                changes: d.convos.iter().filter_map(|c| c.changes.as_ref().map(|(g, _)| (c.convo.clone(), g.clone()))).collect(),
                changes_after: d.convos.iter().filter_map(|c| c.changes.as_ref().map(|(_, k)| (c.convo.clone(), k.clone()))).collect(),
                gap_after: d.convos.iter().filter_map(|c| c.gap.as_ref().map(|(_, k)| (c.convo.clone(), k.clone()))).collect(),
                ask: Some(nonce),
                tails: false, limit: None, desc: HashMap::new(),
                refs: Vec::new(),
            }
        } else {
            let c = &d.convos[0];
            HavenMessage::DmSyncRequest {
                since_timestamp: NOTHING_NEWER,
                both_directions: d.both,
                gap: c.gap.as_ref().map(|(g, _)| g.clone()),
                changes: c.changes.as_ref().map(|(g, _)| Box::new(g.clone())),
                changes_after: c.changes.as_ref().map(|(_, k)| Box::new(k.clone())),
                gap_after: c.gap.as_ref().map(|(_, k)| Box::new(k.clone())),
                ask: Some(nonce),
                newest_first: false, limit: None, until: None, until_mid: None,
                refs: Vec::new(),
            }
        };
        hollow_log!("[HOLLOW-SYNC] Asking {} to continue its DM compare of {} conversation(s)", d.device, d.convos.len());
        out.push((d.device, msg));
    }
    out
}

// ── Responders ──────────────────────────────────────────────────────────────

/// A friend's `DmSyncRequest`, as the responder reads it.
pub(crate) struct FriendAsk {
    pub since: i64,
    pub both: bool,
    pub gap: Option<GapDigest>,
    pub changes: Option<GapDigest>,
    pub changes_after: Option<RowCursor>,
    pub gap_after: Option<RowCursor>,
    pub ask: Option<u64>,
    pub newest_first: bool,
    pub limit: Option<u16>,
    pub until: Option<(i64, String)>,
    pub refs: Vec<String>,
}

/// The pages answering a friend's ask, in send order, and whether to consider asking
/// it back (#152; never for a continuation).
#[derive(Default)]
pub(crate) struct FriendAnswer {
    pub pages: Vec<MessageEnvelope>,
    pub ask_back: bool,
}

/// One compared part's page: its items and echo.
struct PartPage {
    items: Vec<DmSyncItem>,
    echo: ChangeEcho,
}

/// Pack `rows` into a part page: `more` = the cursor past the last row the page
/// covered when rows of the compared days remain: the last item served when a budget
/// ended the page, else `cut_at` (the last row the read covered, served or not).
fn part_page(store: &MessageStore, rows: &[StoredMessage], cut_at: Option<RowCursor>, days: Vec<GapDay>, local_master: &str, asker: &str) -> PartPage {
    let super::sync_handler::SyncPage { items, truncated } = super::sync_handler::dm_sync_items_for(store, rows, local_master, Some(asker));
    let more = if truncated { items.last().map(|i| cursor_of(i.ts, i.mid.as_deref())) } else { cut_at };
    PartPage { items, echo: ChangeEcho { days, more } }
}

/// What a change part comes to.
enum ChangePart {
    /// Not compared (budget, span, cap, an equal digest): no page.
    None,
    /// Parked until the conversation's keys are fresh.
    Parked,
    Page(PartPage),
}

/// The change part of an ask about `convo` from `asker`: its rows of every differing
/// day, both directions, past `after`, less those already on this answer (review N4).
#[allow(clippy::too_many_arguments)]
fn change_part(
    store: &MessageStore,
    asks: &mut impl Book,
    asker: &str,
    convo: &str,
    local_master: &str,
    changes: &GapDigest,
    after: Option<&RowCursor>,
    ask: Option<u64>,
    sibling: bool,
    already: &HashSet<String>,
    now: Instant,
) -> ChangePart {
    if !crate::storage::messages::gap_span_ok(changes) || !cursor_ok(after) {
        return ChangePart::None;
    }
    if !store.dm_change_keys_ready(convo) {
        if ask.is_some() {
            let parked = ParkedAnswer { changes: changes.clone(), changes_after: after.cloned(), ask, sibling, at: now };
            asks.with(|asks| asks.park_answer(asker, convo, parked));
            return ChangePart::Parked;
        }
        return ChangePart::None;
    }
    if !asks.with(|asks| asks.allow(asker, convo, now)) {
        hollow_log!("[HOLLOW-SYNC] DM change compare of {convo} for {asker} over its budget");
        return ChangePart::None;
    }
    let Ok(Some(ours)) = store.dm_change_digest(convo, changes.from, changes.until, 2 * CHANGE_SCAN_MAX) else {
        return ChangePart::None;
    };
    let days = crate::storage::messages::differing_change_days(&ours, changes);
    if days.is_empty() {
        return ChangePart::None;
    }
    let Ok(found) = store.dm_change_rows(convo, &days, (changes.from, changes.until), after, CHANGE_PAGE_ROWS) else {
        return ChangePart::None;
    };
    let cut_at = cut_cursor(found.cut, &found.rows);
    let rows: Vec<StoredMessage> = found.rows.into_iter().filter(|r| r.message_id.as_ref().is_none_or(|m| !already.contains(m))).collect();
    let entries: Vec<GapDay> = ours.days.iter().filter(|d| days.contains(&d.d)).copied().collect();
    ChangePart::Page(part_page(store, &rows, cut_at, entries, local_master, asker))
}

/// The gap part of an ask: `None` when no day differs (nothing to send) or it was not
/// compared.
#[allow(clippy::too_many_arguments)]
fn gap_part(store: &MessageStore, convo: &str, gap: &GapDigest, mine_only: bool, after: Option<&RowCursor>, local_master: &str, asker: &str) -> Option<PartPage> {
    if !cursor_ok(after) {
        return None;
    }
    let found = match store.get_dm_gap_rows(convo, gap, mine_only, after, DM_GAP_PAGE_ROWS) {
        Ok(Some(found)) => found,
        Ok(None) => return None,
        Err(e) => {
            hollow_log!("[HOLLOW-SYNC] DM gap rows of {convo} not read: {e}");
            return None;
        }
    };
    if found.ours.is_empty() {
        return None;
    }
    Some(part_page(store, &found.rows, cut_cursor(found.cut, &found.rows), found.ours, local_master, asker))
}

/// The cursor past the last row of a read that was cut, taken before any row is left
/// out (review F4), so a page emptied by `already` still continues.
fn cut_cursor(cut: bool, rows: &[StoredMessage]) -> Option<RowCursor> {
    if !cut {
        return None;
    }
    rows.last().map(|r| cursor_of(r.timestamp, r.message_id.as_deref()))
}

fn mids_of(items: &[DmSyncItem]) -> impl Iterator<Item = String> + '_ {
    items.iter().filter_map(|i| i.mid.clone())
}

/// The posts `refs` names that `asker` lacks the storage-node ref of and may have it from us
/// (`blob_ref::serve_for`), per conversation (only `convo`'s when given), less those already on
/// this answer. A post served without its ref would tell the asker nothing, so it is left out.
fn ref_pages(store: &MessageStore, refs: &[String], convo: Option<&str>, already: &HashSet<String>, local_master: &str, asker: &str) -> Vec<(String, Vec<DmSyncItem>)> {
    let mut rows: BTreeMap<String, Vec<StoredMessage>> = BTreeMap::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for mid in refs.iter().take(REFS_PER_ASK) {
        if already.contains(mid) || !seen.insert(mid) || !crate::storage::messages::is_row_message_id(Some(mid)) {
            continue;
        }
        let Some(row) = store.dm_row_of(mid) else { continue };
        if convo.is_none_or(|c| c == row.peer_id) && !super::blocklist::is_blocked(&row.peer_id) {
            rows.entry(row.peer_id.clone()).or_default().push(row);
        }
    }
    rows.into_iter()
        .filter_map(|(convo, rows)| {
            let super::sync_handler::SyncPage { mut items, .. } = super::sync_handler::dm_sync_items_for(store, &rows, local_master, Some(asker));
            items.retain(|i| i.file_meta.as_ref().is_some_and(|f| f.blob.is_some()));
            (!items.is_empty()).then_some((convo, items))
        })
        .collect()
}

/// Answer a FRIEND's catch-up ask from `asker` (a device). A blocked asker and a
/// removed device of ours get nothing; the conversation is the asker's master's, so a
/// stranger or a revoked device compares an empty one. A continuation (any cursor)
/// serves only its cursor parts.
pub(crate) fn answer_friend(store: &MessageStore, asks: &mut impl Book, asker: &str, local_master: &str, req: &FriendAsk, now: Instant) -> FriendAnswer {
    if super::blocklist::is_blocked(asker) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a DmSyncRequest from blocked {asker}");
        return FriendAnswer::default();
    }
    if super::roster_book::own_removal(store).is_some() {
        hollow_log!("[HOLLOW-SECURITY] Left a DmSyncRequest from {asker} unanswered: this device was removed");
        return FriendAnswer::default();
    }
    let convo = super::resolver::resolve(asker);
    if req.newest_first {
        let cursor = req.until.as_ref().map(|(ts, mid)| (*ts, mid.as_str()));
        let Some(p) = dm_history::desc_page(store, &convo, !req.both, req.since, cursor, req.limit, local_master, asker) else {
            return FriendAnswer::default();
        };
        hollow_log!("[HOLLOW-SYNC] Serving {} DM(s) of {convo} newest first to {asker} (more={:?}, held_from={:?})", p.items.len(), p.has_more, p.held_from);
        let page = MessageEnvelope::DmSyncBatch {
            messages: p.items, has_more: p.has_more, changes_seen: None, gap_seen: None, ask: req.ask, newest_first: true, held_from: p.held_from, total: None,
        };
        return FriendAnswer { pages: vec![page], ask_back: false };
    }
    let continuation = req.changes_after.is_some() || req.gap_after.is_some();
    let mut pages = Vec::new();
    let mut already: HashSet<String> = HashSet::new();
    let page = |items: Vec<DmSyncItem>, has_more: Option<bool>, gap_seen: Option<ChangeEcho>, changes_seen: Option<ChangeEcho>| MessageEnvelope::DmSyncBatch {
        messages: items, has_more, changes_seen: changes_seen.map(Box::new), gap_seen: gap_seen.map(Box::new), ask: req.ask,
        newest_first: false, held_from: None, total: None,
    };
    if let Some(gap) = req.gap.as_ref().filter(|_| !continuation || req.gap_after.is_some())
        && let Some(p) = gap_part(store, &convo, gap, !req.both, req.gap_after.as_ref(), local_master, asker)
    {
        hollow_log!("[HOLLOW-SYNC] Re-serving {} DM(s) behind {} to {asker} (convo {convo})", p.items.len(), req.since);
        already.extend(mids_of(&p.items));
        pages.push(page(p.items, None, Some(p.echo), None));
    }
    if !continuation {
        // A device lacking part of the conversation serves only from where it vouches.
        let (since, held_from) = vouched_since(store, &convo, req.since, req.both);
        let rows = if req.both {
            store.get_dm_messages_for_sibling(&convo, since, 200)
        } else {
            store.get_dm_messages_since(&convo, since, 200)
        };
        if let Ok(rows) = rows {
            let super::sync_handler::SyncPage { items, truncated } = super::sync_handler::dm_sync_items_for(store, &rows, local_master, Some(asker));
            hollow_log!("[HOLLOW-SYNC] Sending {} DM sync messages to {asker} (convo {convo}, both_directions={})", items.len(), req.both);
            if !items.is_empty() || held_from.is_some() {
                // `truncated` = a budget ended the page early: more remains however short it is.
                let has_more = (truncated || rows.len() >= 200).then_some(true);
                already.extend(mids_of(&items));
                let mut p = page(items, has_more, None, None);
                // A2: a routine ask (it carries a nonce) learns how much it asked for.
                let total = req.ask.map(|_| store.dm_rows_from(&convo, if req.both { since + 1 } else { since }, (!req.both).then_some(true)));
                dm_history::stamp_meta(&mut p, held_from, total);
                pages.push(p);
            }
        }
    }
    if let Some(changes) = req.changes.as_ref().filter(|_| !continuation || req.changes_after.is_some())
        && let ChangePart::Page(p) = change_part(store, asks, asker, &convo, local_master, changes, req.changes_after.as_ref(), req.ask, false, &already, now)
    {
        hollow_log!("[HOLLOW-SYNC] Serving {} changed DM(s) to {asker} (convo {convo})", p.items.len());
        already.extend(mids_of(&p.items));
        pages.push(page(p.items, None, None, Some(p.echo)));
    }
    if !continuation {
        for (_, items) in ref_pages(store, &req.refs, Some(&convo), &already, local_master, asker) {
            hollow_log!("[HOLLOW-SYNC] Handing {asker} back the storage node refs of {} post(s) of its own", items.len());
            pages.push(page(items, None, None, None));
        }
    }
    FriendAnswer { pages, ask_back: !continuation }
}

/// Where a catch-up from `since` starts on a device lacking part of `convo` (it holds a
/// hole): at X, its oldest row above the hole's top, saying so when the ask reached below
/// it. `strict` = the read serves rows strictly after `since`.
fn vouched_since(store: &MessageStore, convo: &str, since: i64, strict: bool) -> (i64, Option<i64>) {
    match store.dm_held_from(convo) {
        Some(x) => {
            let first = if strict { since.saturating_add(1) } else { since };
            if first < x { (if strict { x.saturating_sub(1) } else { x }, Some(x)) } else { (since, None) }
        }
        None => (since, None),
    }
}

/// A sibling's `DmSiblingSyncRequest`, as the responder reads it.
pub(crate) struct SiblingAsk {
    pub per_convo_since: Vec<(String, i64)>,
    pub gaps: HashMap<String, GapDigest>,
    pub changes: HashMap<String, GapDigest>,
    pub changes_after: HashMap<String, RowCursor>,
    pub gap_after: HashMap<String, RowCursor>,
    pub ask: Option<u64>,
    pub tails: bool,
    pub limit: Option<u16>,
    pub desc: HashMap<String, DescCursor>,
    pub refs: Vec<String>,
}

/// Answer our own SIBLING's backfill ask: every conversation, both directions. Only our
/// own unrevoked device is answered, and only while this device is not removed. A
/// conversation we blocked gets no gap or change compare (review N3); at most
/// [`DM_SIBLING_COMPARE_MAX`] change compares an ask. An ask with ANY cursor serves only
/// its cursor parts, for every conversation (review S4b).
pub(crate) fn answer_sibling(store: &MessageStore, asks: &mut impl Book, asker: &str, local_master: &str, req: &SiblingAsk, now: Instant) -> Vec<MessageEnvelope> {
    if !super::resolver::is_own_unrevoked_device(asker, local_master) {
        hollow_log!("[HOLLOW-SYNC] Dropped DmSiblingSyncRequest from non-self peer {asker}");
        return Vec::new();
    }
    if super::roster_book::own_removal(store).is_some() {
        hollow_log!("[HOLLOW-SECURITY] Left a DmSiblingSyncRequest from {asker} unanswered: this device was removed");
        return Vec::new();
    }
    let desc_page = |convo: &str, since: i64, until: Option<&RowCursor>| {
        let cursor = until.map(|c| (c.ts, c.mid.as_str()));
        dm_history::desc_page(store, convo, false, since, cursor, req.limit, local_master, asker).map(|p| MessageEnvelope::DmSiblingSyncBatch {
            convo: convo.to_string(), messages: p.items, has_more: p.has_more, changes_seen: None, gap_seen: None, ask: req.ask,
            newest_first: true, held_from: p.held_from, total: None,
        })
    };
    // 0.15.1 FILL ask: only the conversations it names, each one page below its cursor.
    if !req.desc.is_empty() {
        let mut named: Vec<(&String, &DescCursor)> = req.desc.iter().collect();
        named.sort_by(|a, b| a.0.cmp(b.0));
        return named
            .into_iter()
            .take(dm_history::DESC_PER_ASK)
            .filter(|(convo, _)| !super::blocklist::is_blocked(convo))
            .filter_map(|(convo, c)| desc_page(convo, c.since, c.until.as_ref()))
            .collect();
    }
    let since_map: HashMap<&str, i64> = req.per_convo_since.iter().map(|(c, s)| (c.as_str(), *s)).collect();
    let continuation = !req.changes_after.is_empty() || !req.gap_after.is_empty();
    let convos = store.get_dm_peer_ids();
    hollow_log!("[HOLLOW-SYNC] DmSiblingSyncRequest from sibling {asker}: serving {} conversation(s)", convos.len());
    let mut pages = Vec::new();
    let mut compared = 0usize;
    // Every row this answer serves, each once (an id belongs to one conversation).
    let mut already: HashSet<String> = HashSet::new();
    for convo in convos {
        // 0.15.1: a conversation the asker holds nothing of comes as its newest page.
        if req.tails && !continuation && !since_map.contains_key(convo.as_str()) {
            pages.extend(desc_page(&convo, -1, None));
            continue;
        }
        let page = |items: Vec<DmSyncItem>, has_more: Option<bool>, gap_seen: Option<ChangeEcho>, changes_seen: Option<ChangeEcho>| MessageEnvelope::DmSiblingSyncBatch {
            convo: convo.clone(), messages: items, has_more, changes_seen: changes_seen.map(Box::new), gap_seen: gap_seen.map(Box::new), ask: req.ask,
            newest_first: false, held_from: None, total: None,
        };
        let blocked = super::blocklist::is_blocked(&convo);
        let gap_after = req.gap_after.get(&convo);
        if !blocked
            && (!continuation || gap_after.is_some())
            && let Some(gap) = req.gaps.get(&convo)
            && let Some(p) = gap_part(store, &convo, gap, false, gap_after, local_master, asker)
        {
            already.extend(mids_of(&p.items));
            pages.push(page(p.items, None, Some(p.echo), None));
        }
        if !continuation {
            let asked_since = since_map.get(convo.as_str()).copied().unwrap_or(0);
            let (since, held_from) = vouched_since(store, &convo, asked_since, true);
            match store.get_dm_messages_for_sibling(&convo, since, 200) {
                Ok(rows) if !rows.is_empty() || held_from.is_some() && asked_since < NOTHING_NEWER => {
                    let super::sync_handler::SyncPage { items, truncated } = super::sync_handler::dm_sync_items_for(store, &rows, local_master, Some(asker));
                    let has_more = (truncated || rows.len() >= 200).then_some(true);
                    hollow_log!("[HOLLOW-SYNC] Sending {} sibling DM(s) for convo {convo} to {asker} (has_more={has_more:?})", items.len());
                    already.extend(mids_of(&items));
                    let mut p = page(items, has_more, None, None);
                    let total = req.ask.map(|_| store.dm_rows_from(&convo, since.saturating_add(1), None));
                    dm_history::stamp_meta(&mut p, held_from, total);
                    pages.push(p);
                }
                Ok(_) => {}
                Err(e) => hollow_log!("[HOLLOW-SYNC] sibling sync read failed for {convo}: {e}"),
            }
        }
        let changes_after = req.changes_after.get(&convo);
        if !blocked
            && (!continuation || changes_after.is_some())
            && compared < DM_SIBLING_COMPARE_MAX
            && let Some(changes) = req.changes.get(&convo)
        {
            compared += 1;
            if let ChangePart::Page(p) = change_part(store, asks, asker, &convo, local_master, changes, changes_after, req.ask, true, &already, now) {
                already.extend(mids_of(&p.items));
                pages.push(page(p.items, None, None, Some(p.echo)));
            }
        }
    }
    if !continuation {
        for (convo, messages) in ref_pages(store, &req.refs, None, &already, local_master, asker) {
            hollow_log!("[HOLLOW-SYNC] Handing sibling {asker} the storage node refs of {} post(s) of {convo}", messages.len());
            pages.push(MessageEnvelope::DmSiblingSyncBatch {
                convo, messages, has_more: None, changes_seen: None, gap_seen: None, ask: req.ask, newest_first: false, held_from: None, total: None,
            });
        }
    }
    pages
}

/// [`answer_friend`] on a blocking thread (review F2): its digests and pages are store
/// scans. Nothing when the store does not open.
pub(crate) async fn answer_friend_off_loop(db_path: &str, db_passphrase: &str, asker: &str, local_master: &str, req: FriendAsk) -> FriendAnswer {
    let (path, pass, asker, local) = (db_path.to_string(), db_passphrase.to_string(), asker.to_string(), local_master.to_string());
    tokio::task::spawn_blocking(move || {
        let Ok(store) = MessageStore::lease(&path, &pass) else { return FriendAnswer::default() };
        answer_friend(&store, &mut BookAt(&path), &asker, &local, &req, Instant::now())
    })
    .await
    .unwrap_or_default()
}

/// [`answer_sibling`] on a blocking thread (review F2): up to 128 change compares and
/// every conversation's pages.
pub(crate) async fn answer_sibling_off_loop(db_path: &str, db_passphrase: &str, asker: &str, local_master: &str, req: SiblingAsk) -> Vec<MessageEnvelope> {
    let (path, pass, asker, local) = (db_path.to_string(), db_passphrase.to_string(), asker.to_string(), local_master.to_string());
    tokio::task::spawn_blocking(move || {
        let Ok(store) = MessageStore::lease(&path, &pass) else { return Vec::new() };
        answer_sibling(&store, &mut BookAt(&path), &asker, &local, &req, Instant::now())
    })
    .await
    .unwrap_or_default()
}

/// The change pages our parked answers now send (review B1), budget charged now.
pub(crate) fn ready_answers(store: &MessageStore, asks: &mut impl Book, local_master: &str, now: Instant) -> Vec<(String, MessageEnvelope)> {
    let (convos, _) = asks.with(|asks| asks.parked_convos(now));
    let ready: HashSet<String> = convos.into_iter().filter(|c| store.dm_change_keys_ready(c)).collect();
    if ready.is_empty() {
        return Vec::new();
    }
    let parked = asks.with(|asks| {
        let mut is_ready = |c: &str| ready.contains(c);
        asks.take_ready_answers(&mut is_ready, now)
    });
    let mut out = Vec::new();
    for (asker, convo, p) in parked {
        let ChangePart::Page(page) = change_part(store, asks, &asker, &convo, local_master, &p.changes, p.changes_after.as_ref(), p.ask, p.sibling, &HashSet::new(), now) else {
            continue;
        };
        let (changes_seen, messages) = (Some(Box::new(page.echo)), page.items);
        let envelope = if p.sibling {
            MessageEnvelope::DmSiblingSyncBatch { convo, messages, has_more: None, changes_seen, gap_seen: None, ask: p.ask, newest_first: false, held_from: None, total: None }
        } else {
            MessageEnvelope::DmSyncBatch { messages, has_more: None, changes_seen, gap_seen: None, ask: p.ask, newest_first: false, held_from: None, total: None }
        };
        out.push((asker, envelope));
    }
    out
}

// ── Landing ─────────────────────────────────────────────────────────────────

/// Bound what a DM page makes us verify BEFORE any check runs (HOL-SEC-255, the DM twin
/// of `sync_handler::cap_page_changes`): per item at most three reactions per reactor
/// spelling and `ITEM_REACTIONS_MAX` in all, at most two parties' removals; per page
/// `PAGE_VERIFY_BUDGET` checks, the items' own first. Returns whether it dropped any.
pub(crate) fn cap_dm_page_changes(items: &mut [DmSyncItem]) -> bool {
    use super::sync_handler::{ITEM_REACTIONS_MAX, PAGE_VERIFY_BUDGET};
    let per = crate::storage::messages::REACTIONS_PER_REACTOR;
    let mut cut = false;
    let mut left = PAGE_VERIFY_BUDGET.saturating_sub(items.len());
    for item in items.iter_mut() {
        let before = item.reactions.len() + item.unreacts.len();
        let mut seen: HashMap<String, usize> = HashMap::new();
        item.reactions.retain(|r| {
            let n = seen.entry(r.p.clone()).or_default();
            *n += 1;
            *n <= per
        });
        item.reactions.truncate(ITEM_REACTIONS_MAX.min(left));
        left -= item.reactions.len();
        item.unreacts.truncate((2 * crate::storage::messages::DM_UNREACTS_PER_PARTY).min(left));
        left -= item.unreacts.len();
        cut |= item.reactions.len() + item.unreacts.len() < before;
    }
    if cut {
        hollow_log!("[HOLLOW-SECURITY] A DM page carried more reactions than we judge: the surplus was dropped unjudged");
    }
    cut
}

/// Every change stamp an item carries is within `limit` (review S5b): one past it
/// skips the item whole, judged before any write, and a later sync takes it.
pub(crate) fn item_stamps_ok(msg: &DmSyncItem, limit: StampLimit) -> bool {
    [msg.edited_at, msg.hidden_at]
        .into_iter()
        .flatten()
        .chain(msg.reactions.iter().chain(&msg.unreacts).map(|r| r.ts))
        .all(|at| limit.allows(at))
}

/// What a page's landing did.
#[derive(Default)]
pub(crate) struct Landed {
    pub events: Vec<NetworkEvent>,
    pub new_count: u32,
    pub heard: Heard,
    /// The page's transaction failed, so none of it is here: the next catch-up brings it.
    pub dropped: bool,
}

/// Land one DM page's items into `convo`. `invert` = the items come from a friend, whose
/// `mine` is the opposite of ours. Every item passes its gates in order: a well-formed id
/// (HOL-SEC-253), every stamp within its limit, the backfill signature, the row-scope and
/// held-row gates; then the row, edit, card, deletion and file card, removals before adds.
pub(crate) fn land_dm_items(store: &MessageStore, items: &[DmSyncItem], convo: &str, local_peer: &str, invert: bool, peer_str: &str, cut: bool) -> Landed {
    // A page that left something for a later sync is no "nothing to apply" (review F5).
    let mut cut = cut;
    let limit = StampLimit::stored_now();
    let key_limit = crate::node::frame_auth::stored_stamp_limit(crate::node::frame_auth::now_ms());
    let held: Vec<&str> = items.iter().filter_map(|m| m.mid.as_deref()).collect();
    let before = store.dm_change_snapshot(&held, local_peer, key_limit).ok();
    let mut landed = Landed::default();
    let mut inserted = false;
    let dropped = |e: String| {
        hollow_log!("[HOLLOW-SYNC] Dropped a page of DMs from {peer_str}: {e}");
        Landed { dropped: true, ..Landed::default() }
    };
    if let Err(e) = store.begin_transaction() {
        return dropped(e);
    }
    let mut pk_cache = PkCache::new();
    for msg in items {
        let is_mine = if invert { !msg.mine } else { msg.mine };
        if !crate::storage::messages::is_row_message_id(msg.mid.as_deref()) {
            hollow_log!("[HOLLOW-SECURITY] REJECTED a synced DM from {peer_str}: no well-formed message id");
            continue;
        }
        if !item_stamps_ok(msg, limit) {
            hollow_log!("[HOLLOW-SECURITY] Skipped synced DM {:?} from {peer_str}: a change dated past what we take", msg.mid);
            cut = true;
            continue;
        }
        // The signer is always a MASTER, in the FRIEND conversation's direction.
        let (sender_m, recipient_m): (&str, &str) = if is_mine { (local_peer, convo) } else { (convo, local_peer) };
        // Backfill signature rule (0.8.5): Valid or nothing; the digest is recomputed
        // from the shipped card when there is one.
        let lp_digest = crypto_handler::backfill_lp_digest(msg.lp.as_deref(), msg.lp_digest.as_deref());
        let extras = crypto_handler::SignedExtras {
            mid: msg.mid.as_deref(),
            reply_to: msg.reply_to.as_deref(),
            file_id: msg.file_id.as_deref(),
            order_us: msg.order_us,
            lp_digest: lp_digest.as_deref(),
            album: msg.album.as_deref(), blob_pin: msg.blob_pin.as_deref().map(String::as_str), ext: msg.msg_ext.as_deref(),
        };
        let sig_check = check_backfill_signature(
            sender_m, "dm", recipient_m, msg.ts, msg.edited_at, &extras, &msg.t,
            msg.sig.as_deref(), msg.pk.as_deref(), &mut pk_cache,
        );
        // SECURITY: drop the whole item: the edit, file card, reactions and hidden flag ride it.
        if !sig_check.is_acceptable() {
            hollow_log!(
                "[HOLLOW-SECURITY] REJECTED synced DM from {peer_str} (convo {convo}, is_mine={is_mine}) — {} (mid={:?}, ts={})",
                sig_check.reject_reason(), msg.mid, msg.ts
            );
            continue;
        }
        let scope = message_ops::RowScope::Dm { convo, is_mine };
        if !message_ops::change_may_touch_row(store, &scope, msg.mid.as_deref()) {
            continue;
        }
        if !message_ops::copy_names_held_dm_row(store, &extras) {
            hollow_log!("[HOLLOW-SECURITY] REJECTED synced DM {:?} from {peer_str}: its signed slots differ from the message we hold", msg.mid);
            continue;
        }
        let Some(mid) = msg.mid.as_deref() else { continue };
        let already_exists = store.dm_message_exists(mid);
        // The same message stored without a mid takes this copy instead of a duplicate
        // row; a row with a mid never does.
        let reconciled = !already_exists
            && store
                .reconcile_dm_by_timestamp(local_peer, convo, is_mine, &msg.t, msg.ts, msg.edited_at, msg.sig.as_deref(), msg.pk.as_deref(), &extras)
                .unwrap_or(false);
        let edited = |events: &mut Vec<NetworkEvent>, at: i64| events.push(NetworkEvent::DmMessageEdited {
            peer_id: convo.to_string(), message_id: mid.to_string(), new_text: msg.t.clone(), edited_at: at,
            signature: msg.sig.clone(), public_key: msg.pk.clone(),
        });
        if reconciled {
            inserted = true;
            edited(&mut landed.events, msg.edited_at.unwrap_or(msg.ts));
        }
        if !already_exists && !reconciled {
            if let Ok(id) = store.insert_dm(
                local_peer, convo, &msg.t, is_mine, msg.ts, msg.sig.as_deref(), msg.pk.as_deref(), Some(mid),
                msg.reply_to.as_deref(), msg.file_id.as_deref(), msg.order_us, msg.album.as_deref(),
                crate::storage::messages::RowV4::of(&extras),
            ) && id > 0
            {
                inserted = true;
                landed.new_count += 1;
                // edit_dm_message would skip it (same words): stamp the edit date directly.
                if let Some(edit_ts) = msg.edited_at {
                    let _ = store.set_dm_message_edited_at(mid, edit_ts, limit);
                }
            }
        } else if let Some(edit_ts) = msg.edited_at {
            if store.edit_dm_message(mid, &msg.t, edit_ts, msg.sig.as_deref(), msg.pk.as_deref(), limit).unwrap_or(false) {
                edited(&mut landed.events, edit_ts);
            } else {
                // The words already match (a drained edit): mark that row edited only.
                message_ops::stamp_same_words_dm_edit(store, mid, edit_ts, msg.sig.as_deref(), limit);
            }
        }
        // A row refused above (HOL-SEC-252: a channel post holds its id) or not written
        // takes no card, deletion, file card or reaction, and nothing is announced (F7).
        if !store.dm_message_exists(mid) {
            continue;
        }
        // The card the item's signature covers, on every branch above.
        if sig_check == BackfillSig::Valid
            && let Some(lp) = msg.lp.as_deref()
            && message_ops::apply_synced_link_preview(store, false, mid, &msg.t, msg.edited_at.unwrap_or(msg.ts), lp, msg.sig.as_deref(), msg.pk.as_deref())
        {
            landed.events.push(NetworkEvent::DmLinkPreviewUpdated { peer_id: convo.to_string(), message_id: mid.to_string(), preview: Some(lp.clone()) });
        }
        // A deletion lands ONLY with the author's own deletion proof (REJECT-ABSENT, 0.8.4).
        if let Some(hidden_ts) = msg.hidden_at
            && message_ops::apply_verified_dm_deletion(store, local_peer, mid, hidden_ts, msg.hidden_sig.as_deref(), msg.hidden_pk.as_deref(), &mut pk_cache)
        {
            landed.events.push(NetworkEvent::DmMessageDeleted { peer_id: convo.to_string(), message_id: mid.to_string(), deleted_at: hidden_ts });
        }
        // The file card, filed under the conversation MASTER where its row is.
        if let Some(fm) = file_handler::synced_file_meta(store, msg.file_meta.as_ref(), msg.file_id.as_deref(), Some(mid), sender_m, recipient_m) {
            let thumb = file_handler::accept_header_thumb(fm.thumb.clone(), fm.img, &fm.mime);
            let _ = store.insert_file_metadata(
                &fm.fid, &fm.name, &fm.ext, &fm.mime, fm.size, 0, fm.img, fm.w, fm.h,
                Some(mid), "dm", convo, sender_m, false, fm.ts, fm.vthumb.as_ref(), thumb.as_deref(), fm.sha256.as_deref(),
            );
            // A carried blob ref is judged on its own (author's counted device, grant, size).
            super::blob_ref::ingest_synced(store, local_peer, peer_str, fm);
            landed.events.push(NetworkEvent::FileHeaderReceived {
                file_id: fm.fid.clone(), file_name: fm.name.clone(), size_bytes: fm.size, is_image: fm.img,
                width: fm.w, height: fm.h, message_id: mid.to_string(), sender_id: sender_m.to_string(),
                server_id: String::new(), channel_id: convo.to_string(), video_thumb: fm.vthumb.clone(),
                thumb_b64: thumb,
            });
        }
        landed.events.extend(message_ops::land_synced_dm_reactions(store, convo, mid, &msg.reactions, &msg.unreacts, local_peer, limit));
    }
    if let Err(e) = store.commit_transaction() {
        let _ = store.rollback_transaction();
        return dropped(e);
    }
    let after = store.dm_change_snapshot(&held, local_peer, key_limit).ok();
    landed.heard = Heard { applied_nothing: !cut && !inserted && before.is_some() && before == after, inserted };
    landed
}

/// Hear the compares a landed page answers and say whether a continuation follows.
/// A page naming another nonce settles and continues nothing (it still landed).
#[allow(clippy::too_many_arguments)]
pub(crate) fn hear_page(asks: &mut DmChangeAsks, device: &str, convo: &str, ask: Option<u64>, gap_seen: Option<&ChangeEcho>, changes_seen: Option<&ChangeEcho>, heard: Heard, now: Instant) -> bool {
    asks.hear(device, convo, ask, gap_seen, changes_seen, heard, now)
}

/// A friend's `DmSyncBatch` (or a sibling answering our friend-shaped ask).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn receive_friend_batch(
    event_tx: &tokio::sync::mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    channel_sync_sent: &mut HashMap<String, Instant>,
    db_path: &str,
    db_passphrase: &str,
    peer_str: &str,
    local_peer_str: &str,
    mut messages: Vec<DmSyncItem>,
    has_more: Option<bool>,
    echoes: (Option<Box<ChangeEcho>>, Option<Box<ChangeEcho>>),
    ask: Option<u64>,
    meta: PageMeta,
) {
    hollow_log!("[HOLLOW-SYNC] Received {} DM sync messages from {peer_str} (has_more: {has_more:?})", messages.len());
    // The conversation is the sender's MASTER (the transport target stays the device).
    let convo = super::resolver::resolve(peer_str);
    let from_sibling = super::resolver::same_identity(peer_str, local_peer_str);
    // BLOCK GUARD: a blocked friend backfills nothing either. Siblings are exempt.
    if !from_sibling && super::blocklist::is_blocked(peer_str) {
        return;
    }
    if super::resolver::is_disowned_own_id(peer_str, local_peer_str) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a DM sync batch from {peer_str}, an id of ours that is no device of ours");
        return;
    }
    if messages.len() > super::sync_handler::PAGE_ITEMS_MAX {
        hollow_log!("[HOLLOW-SECURITY] Refused a DM page of {} items from {peer_str}", messages.len());
        return;
    }
    // HOL-SEC-259: only an answer to an ask of ours lands, and at most a window's worth,
    // before any verify.
    if !super::dm_change_asks::with(db_path, |asks| asks.admit_page(peer_str, Instant::now())) {
        hollow_log!("[HOLLOW-SECURITY] Refused a DM page from {peer_str}: it answers no ask of ours, or past its budget");
        return;
    }
    // `mine` is RESPONDER-relative: a friend's is the opposite of ours, a sibling's the same.
    if meta.newest_first {
        dm_history::receive_desc_page(event_tx, db_path, db_passphrase, peer_str, local_peer_str, &convo, messages, has_more, meta.held_from, ask, !from_sibling).await;
        return;
    }
    let (walk, counted) = legacy_or_counted(db_path, peer_str, &convo, ask, meta.total, meta.held_from);
    let cut = cap_dm_page_changes(&mut messages);
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let landed = land_dm_items(&store, &messages, &convo, local_peer_str, !from_sibling, peer_str, cut);
    if landed.dropped {
        // Ends the chain: a next page past rows that are not here would leave them out.
        let _ = event_tx.send(NetworkEvent::DmSyncCompleted { peer_id: convo, new_message_count: 0 }).await;
        return;
    }
    if has_more != Some(true) {
        store.answered_mid_reask("dm", &convo, "");
    }
    for ev in landed.events {
        let _ = event_tx.send(ev).await;
    }
    let (gap_seen, changes_seen) = echoes;
    let continues = super::dm_change_asks::with(db_path, |asks| {
        hear_page(asks, peer_str, &convo, ask, gap_seen.as_deref(), changes_seen.as_deref(), landed.heard, Instant::now())
    });
    // 0.15.0-interop: an old app's walk of our hole goes on under its own nonces.
    let walked = walk.as_ref().is_some_and(|w| dm_history::walk_on(ws_cmd_tx, db_path, db_passphrase, peer_str, local_peer_str, &convo, w, &messages, has_more == Some(true), meta.held_from, false));
    let turned = has_more == Some(true)
        && counted.as_ref().is_some_and(|(c, total)| dm_history::turn_to_newest(ws_cmd_tx, db_path, db_passphrase, peer_str, &convo, c, &messages, *total));
    // Paging carries the multi-device both-direction mode forward.
    if has_more == Some(true) && walk.is_none() && !walked && !turned {
        let multi_device = !super::resolver::devices_for(local_peer_str).is_empty();
        match super::sync_handler::dm_next_page_since(&messages, multi_device) {
            Some(since) if !super::sync_handler::dm_page_asked(channel_sync_sent, peer_str, &convo, since) => {
                // HOL-SEC-259: paced per friend identity; a held ask goes when the window frees.
                if super::dm_change_asks::with(db_path, |asks| asks.next_page(peer_str, since, multi_device, Instant::now())) {
                    hollow_log!("[HOLLOW-SYNC] Requesting next DM page from {peer_str} since {since} (both_directions={multi_device})");
                    super::olm_lane::carry(ws_cmd_tx, peer_str, None, &dm_next_page_request(since, multi_device), super::olm_lane::NoSession::Queue);
                } else {
                    hollow_log!("[HOLLOW-SYNC] Holding the next DM page ask to {peer_str} since {since}: its pages this minute are asked");
                }
            }
            Some(_) => {}
            None => hollow_log!("[HOLLOW-SYNC] DM page from {peer_str} cannot advance; the next catch-up takes the rest"),
        }
    }
    hollow_log!("[HOLLOW-SYNC] DM sync: {} new messages from {peer_str}", landed.new_count);
    // Dart reloads the thread from the store on this: after every page that wrote a row
    // (its chain may stop before it ends, review F3), else once a chain ends (N7).
    if landed.heard.inserted || (has_more != Some(true) && !continues) {
        let _ = event_tx.send(NetworkEvent::DmSyncCompleted { peer_id: convo, new_message_count: landed.new_count }).await;
    }
}

/// What a DM page says beside its rows since 0.15.1 (`DmSyncBatch::newest_first`,
/// `held_from`, `total`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PageMeta {
    pub newest_first: bool,
    pub held_from: Option<i64>,
    pub total: Option<u32>,
}

/// For an ascending page naming one of our nonces: the newest-first ask an old app
/// answered ascending (0.15.0-interop: its walk), else the routine ask a first page
/// with `total` answers (A2).
///
/// Also: a page with NO nonce answering a fill of ours (0.14-interop: an app that reads
/// no newest-first ask, see `DmHistory::take_deaf`), and a page whose responder holds
/// the stretch only from X (`held_from`): neither ends anything, and the filler passes
/// that holder over for the conversation.
pub(crate) fn legacy_or_counted(db_path: &str, peer: &str, convo: &str, ask: Option<u64>, total: Option<u32>, held_from: Option<i64>) -> (Option<Asked>, Option<(Counted, u32)>) {
    let now = Instant::now();
    if held_from.is_some() {
        super::dm_change_asks::with(db_path, |a| a.history.mark_short(peer, convo, now));
    }
    let Some(nonce) = ask else {
        if super::dm_change_asks::with(db_path, |a| a.history.take_deaf(peer, convo, now)) {
            hollow_log!("[HOLLOW-SYNC] {peer} answered our older-page ask of {convo} without its nonce: not asked to fill again this session");
        }
        return (None, None);
    };
    super::dm_change_asks::with(db_path, |a| {
        a.history.note_echo(peer, now);
        let walk = a.history.take_legacy(nonce, peer, convo, Instant::now());
        let counted = total.filter(|_| walk.is_none()).and_then(|t| a.history.take_counted(nonce, peer, convo).map(|c| (c, t)));
        (walk, counted)
    })
}

/// Our own sibling's `DmSiblingSyncBatch` for conversation `convo`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn receive_sibling_batch(
    event_tx: &tokio::sync::mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    channel_sync_sent: &mut HashMap<String, Instant>,
    db_path: &str,
    db_passphrase: &str,
    peer_str: &str,
    local_peer_str: &str,
    convo: String,
    mut messages: Vec<DmSyncItem>,
    has_more: Option<bool>,
    echoes: (Option<Box<ChangeEcho>>, Option<Box<ChangeEcho>>),
    ask: Option<u64>,
    meta: PageMeta,
) {
    if !super::resolver::is_own_unrevoked_device(peer_str, local_peer_str) {
        hollow_log!("[HOLLOW-SYNC] Dropped DmSiblingSyncBatch from non-self peer {peer_str}");
        return;
    }
    // A conversation we blocked takes nothing, however our sibling's copy holds it (N3).
    if super::blocklist::is_blocked(&convo) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a sibling DM page of blocked {convo}");
        return;
    }
    hollow_log!("[HOLLOW-SYNC] Received {} sibling DM(s) for convo {convo} from {peer_str} (has_more: {has_more:?})", messages.len());
    if messages.len() > super::sync_handler::PAGE_ITEMS_MAX {
        hollow_log!("[HOLLOW-SECURITY] Refused a sibling DM page of {} items from {peer_str}", messages.len());
        return;
    }
    // Only an answer to an ask of ours lands (HOL-SEC-259's sibling twin), before any verify.
    if !super::dm_change_asks::with(db_path, |asks| asks.admit_sibling_page(peer_str, Instant::now())) {
        hollow_log!("[HOLLOW-SECURITY] Refused a sibling DM page from {peer_str}: it answers no ask of ours");
        return;
    }
    if meta.newest_first {
        dm_history::receive_desc_page(event_tx, db_path, db_passphrase, peer_str, local_peer_str, &convo, messages, has_more, meta.held_from, ask, false).await;
        return;
    }
    let (walk, counted) = legacy_or_counted(db_path, peer_str, &convo, ask, meta.total, meta.held_from);
    let cut = cap_dm_page_changes(&mut messages);
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    let landed = land_dm_items(&store, &messages, &convo, local_peer_str, false, peer_str, cut);
    if landed.dropped {
        // Ends the chain: a next page past rows that are not here would leave them out.
        let _ = event_tx.send(NetworkEvent::DmSyncCompleted { peer_id: convo, new_message_count: 0 }).await;
        return;
    }
    for ev in landed.events {
        let _ = event_tx.send(ev).await;
    }
    let (gap_seen, changes_seen) = echoes;
    let continues = super::dm_change_asks::with(db_path, |asks| {
        hear_page(asks, peer_str, &convo, ask, gap_seen.as_deref(), changes_seen.as_deref(), landed.heard, Instant::now())
    });
    let walked = walk.as_ref().is_some_and(|w| dm_history::walk_on(ws_cmd_tx, db_path, db_passphrase, peer_str, local_peer_str, &convo, w, &messages, has_more == Some(true), meta.held_from, true));
    let turned = has_more == Some(true)
        && counted.as_ref().is_some_and(|(c, total)| dm_history::turn_to_newest(ws_cmd_tx, db_path, db_passphrase, peer_str, &convo, c, &messages, *total));
    if has_more == Some(true) && walk.is_none() && !walked && !turned {
        match super::sync_handler::dm_next_page_since(&messages, true) {
            Some(since) if !super::sync_handler::dm_page_asked(channel_sync_sent, peer_str, &convo, since) => {
                hollow_log!("[HOLLOW-SYNC] Requesting next sibling DM page for {convo} from {peer_str} since {since}");
                super::dm_change_asks::with(db_path, |asks| asks.grant_sibling(peer_str, Instant::now()));
                super::olm_lane::carry(ws_cmd_tx, peer_str, None, &super::sync_handler::sibling_next_page_request(&store, &convo, since), super::olm_lane::NoSession::Queue);
            }
            Some(_) => {}
            None => hollow_log!("[HOLLOW-SYNC] Sibling DM page for {convo} cannot advance; the next backfill takes the rest"),
        }
    }
    hollow_log!("[HOLLOW-SYNC] Sibling DM sync: {} new messages for convo {convo}", landed.new_count);
    if landed.heard.inserted || (has_more != Some(true) && !continues) {
        let _ = event_tx.send(NetworkEvent::DmSyncCompleted { peer_id: convo, new_message_count: landed.new_count }).await;
    }
}

/// The periodic DM compare work (the change-key tick): parked answers whose keys are
/// now fresh, parked change-only asks, and due continuations, read on a blocking thread
/// and sent from the loop.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_parked(
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    event_tx: &tokio::sync::mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, Instant>,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let now = Instant::now();
    let (idle, due_pages) = super::dm_change_asks::with(db_path, |asks| {
        asks.prune(now);
        let due = asks.due_next_pages(now);
        (asks.is_idle(), due)
    });
    for (device, held) in due_pages {
        hollow_log!("[HOLLOW-SYNC] Requesting the held next DM page from {device} since {}", held.since);
        super::olm_lane::carry(ws_cmd_tx, &device, None, &dm_next_page_request(held.since, held.both), super::olm_lane::NoSession::Queue);
    }
    if idle {
        return;
    }
    let (path, pass, local) = (db_path.to_string(), db_passphrase.to_string(), local_master.to_string());
    let (answers, sends) = tokio::task::spawn_blocking(move || {
        let Ok(store) = MessageStore::lease(&path, &pass) else { return (Vec::new(), Vec::new()) };
        let mut book = BookAt(&path);
        let answers = ready_answers(&store, &mut book, &local, now);
        let mut sends = ready_asks(&store, &mut book, now);
        sends.extend(due_continuations(&store, &mut book, now));
        (answers, sends)
    })
    .await
    .unwrap_or_default();
    for (device, msg) in sends {
        super::olm_lane::carry(ws_cmd_tx, &device, None, &msg, super::olm_lane::NoSession::Queue);
    }
    for (device, page) in answers {
        super::swarm::send_dm_sync_reply(
            olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers, pending_messages, key_request_in_flight,
            device_keypair, device_peer_id, &device, &page,
        )
        .await;
    }
}
