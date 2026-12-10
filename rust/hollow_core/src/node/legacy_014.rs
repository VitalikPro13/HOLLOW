//! 0.14-interop for the channel history asker (HISTORY_SYNC_PLAN §3.1). An app older than
//! 0.15 echoes no ask nonce and serves every channel sync ask ascending. Until 0.14
//! interop ends (the first release after 0.15 has been out about a week) its pages are
//! taken as plain catch-up pages, and a channel only old apps can give us is walked the
//! old way into a CLAIMED hole a 0.15 member later confirms. RAM only; every call site
//! is tagged `0.14-interop`. To delete: this file, its `mod` line, `Shape::Asc::walk`,
//! `ChannelAsks::{take_unnamed_asc, note_legacy, is_legacy, legacy}` and the tagged lines;
//! `mid_commit::live_legacy_held_back` then reads `false` for [`legacy_mid_live_ok`].
//!
//! A 0.15 peer that strips its nonce gets exactly this treatment and nothing better: its
//! page lands as a catch-up (never moves a hole, never claims a start) and it is asked no
//! descending page again this session. A nonce-less page names no ask, so with two open
//! to one device it is matched to the older (an old app answers in order) and trimmed to
//! that ask's shape; a wrong match costs a follow, never a row outside what was asked.

use std::collections::HashMap;
use std::time::Instant;

use super::channel_asks::{ChannelAsks, Holder, Shape, Slot, Taken};
use super::types::{HavenMessage, SyncMessageItem};

/// L1 + L2: a page without a nonce answers at most the newest ascending catch-up or ask
/// aside we sent that device for this channel, and marks the device as an old app.
pub(crate) fn take(asks: &mut ChannelAsks, sid: &str, cid: &str, from: &str, now: Instant) -> Option<Taken> {
    asks.note_legacy(from);
    asks.take_unnamed_asc(sid, cid, from, now)
}

/// An old app serves below `from_row` and, as its next pages are asked from the
/// cursor's millisecond on (`channel_next_page_request`), rows at or before the cursor
/// again: what lies outside the ask is left out rather than refusing the page.
pub(crate) fn trim_to_ask(shape: &Shape, items: &mut Vec<SyncMessageItem>) {
    if let Shape::Asc { after, from_row, .. } = shape {
        items.retain(|m| {
            from_row.is_none_or(|r| m.ts >= r)
                && after.as_ref().is_none_or(|(ts, mid)| m.mid.as_ref().is_some_and(|id| (m.ts, id.as_str()) > (*ts, mid.as_str())))
        });
    }
}

/// L3: every holder online is an old app: ask one of them for the whole history from the
/// start, the 0.14 join. Whether it was asked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_walk(
    asks: &mut ChannelAsks,
    store: &crate::storage::MessageStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    via: &mut super::sync_handler::Via,
    sid: &str,
    cid: &str,
    holders: &[Holder],
    now: Instant,
) -> bool {
    let _ = store;
    if holders.is_empty() || !holders.iter().all(|h| asks.is_legacy(&h.device)) {
        return false;
    }
    let mut old: Vec<&Holder> = holders.iter().collect();
    old.sort_by(|a, b| a.device.cmp(&b.device));
    let device = old[0].device.clone();
    let shape = Shape::Asc { after: None, from_row: None, walk: true };
    let Some(nonce) = asks.record(sid, cid, &device, Slot::Aside, shape, None, now) else { return false };
    hollow_log!("[HOLLOW-SYNC] Only older apps hold {cid} in {sid}: asking {device} for it from the start");
    let ask = HavenMessage::ChannelSyncRequest {
        server_id: sid.to_string(),
        channel_id: cid.to_string(),
        since_timestamp: -1,
        sender_timestamps: HashMap::new(),
        gap: None,
        partial_ok: true,
        until: None,
        newest_first: false,
        limit: None,
        from_row: None,
        until_mid: None,
        after_mid: None,
        ask: Some(nonce),
        gap_after: None,
        changes: None,
        changes_after: None, mids: None,
    };
    super::sync_handler::send_via(ws_cmd_tx, via, &device, &ask);
    true
}

/// L3: the walk reached the old app's start with nothing held back: the channel stands
/// on that one identity's word, a CLAIMED hole at its oldest row, so this device serves
/// all it holds while saying where it vouches from, until a 0.15 member confirms.
pub(crate) fn finish_walk(store: &crate::storage::MessageStore, sid: &str, cid: &str, by: &str) {
    let Some(oldest) = store.channel_oldest_row(sid, cid, i64::MIN) else { return };
    if let Err(e) = store.claim_hole_at(sid, cid, (oldest.0, &oldest.1), by, super::types::now_ms()) {
        hollow_log!("[HOLLOW-SYNC] Could not keep where {cid} starts after an old app's walk: {e}");
    }
}

/// HOL-SEC-300: whether a live frame may still bring a NEW row under a legacy (pre-0.15)
/// message id to `receiver` (our master). True while 0.14 apps are about; once this file
/// is deleted such a post waits for the catch-up its refusal queues.
pub(crate) fn legacy_mid_live_ok(receiver: &str) -> bool {
    #[cfg(test)]
    if LEGACY_LIVE_ENDED.lock().unwrap_or_else(|p| p.into_inner()).contains(receiver) {
        return false;
    }
    let _ = receiver;
    true
}

/// Test only: receivers for which 0.14 interop has ended.
#[cfg(test)]
static LEGACY_LIVE_ENDED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn end_legacy_live_for(receiver: &str, ended: bool) {
    let mut set = LEGACY_LIVE_ENDED.lock().unwrap_or_else(|p| p.into_inner());
    if ended {
        set.insert(receiver.to_string());
    } else {
        set.remove(receiver);
    }
}

/// Test only: devices that answer channel sync asks as a 0.14.x app does (no nonce echo,
/// no newest-first, cursor or `from_row`: every page ascending from `since`).
#[cfg(test)]
static OLD_APPS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn act_as_old_app(device: &str, old: bool) {
    let mut apps = OLD_APPS.lock().unwrap_or_else(|p| p.into_inner());
    if old {
        apps.insert(device.to_string());
    } else {
        apps.remove(device);
    }
}

/// 0.14-interop, test only: the shape an old app would read from `shape`.
#[cfg(test)]
pub(crate) fn as_old_app(device: &str, shape: super::sync_handler::PageShape) -> super::sync_handler::PageShape {
    if OLD_APPS.lock().unwrap_or_else(|p| p.into_inner()).contains(device) {
        super::sync_handler::PageShape::default()
    } else {
        shape
    }
}

/// Test only: devices that never answer a channel sync ask (a harness test answers for
/// them, with pages of its own making).
#[cfg(test)]
static SILENT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn keep_silent(device: &str, silent: bool) {
    let mut set = SILENT.lock().unwrap_or_else(|p| p.into_inner());
    if silent {
        set.insert(device.to_string());
    } else {
        set.remove(device);
    }
}

#[cfg(test)]
pub(crate) fn is_silent(device: &str) -> bool {
    SILENT.lock().unwrap_or_else(|p| p.into_inner()).contains(device)
}

