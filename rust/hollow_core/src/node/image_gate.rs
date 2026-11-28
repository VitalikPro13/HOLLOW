//! The one door a peer's image passes before any native decoder sees it (AR-28): the
//! pure-Rust check of [`super::image_check`], once per exact bytes, its verdict kept in
//! `image_verdicts` so a render path never decodes twice.
//!
//! Every surface that hands peer image bytes to Dart (or to the overlay's browser
//! source) without a tap asks here first and shows its honest fallback on `false`.

use std::sync::mpsc;
use std::collections::HashSet;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use super::image_check::{self, Budget, Facts, Refusal, RULE};
use crate::storage::MessageStore;

/// Checks running at once: each may hold a few hundred MB of decoded pixels.
const MAX_RUNNING: usize = 2;
/// How long a caller waits for a free slot before giving up for now.
pub(crate) const SLOT_WAIT: Duration = Duration::from_secs(60);
/// Slack past the check's own deadline before the caller stops waiting on its thread.
const JOIN_SLACK: Duration = Duration::from_secs(5);

/// How one bounded run ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Pass(Facts),
    Refused(Refusal),
    /// No slot or no thread: says nothing about the bytes, so it is never kept.
    Busy,
}

/// Hex SHA-256 of `bytes`, the key a verdict is kept under.
pub(crate) fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

fn slots() -> &'static (Mutex<usize>, Condvar) {
    static SLOTS: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();
    SLOTS.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

struct Slot;

impl Slot {
    fn take(wait: Duration) -> Option<Slot> {
        let (lock, cvar) = slots();
        let guard = lock.lock().ok()?;
        let (mut running, timeout) = cvar.wait_timeout_while(guard, wait, |n| *n >= MAX_RUNNING).ok()?;
        if timeout.timed_out() && *running >= MAX_RUNNING {
            return None;
        }
        *running += 1;
        Some(Slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let (lock, cvar) = slots();
        if let Ok(mut running) = lock.lock() {
            *running = running.saturating_sub(1);
        }
        cvar.notify_one();
    }
}

#[cfg(test)]
fn run_bounded(bytes: &[u8], slot_wait: Duration) -> Outcome {
    run_marked(bytes, slot_wait, || {})
}

/// The check on a thread of its own, at most [`MAX_RUNNING`] at once, waiting at most
/// `slot_wait` for a slot; `started` runs once a slot is taken, before the decode. A
/// decoder that never returns keeps only its own slot; the caller stops waiting at the
/// deadline.
fn run_marked(bytes: &[u8], slot_wait: Duration, started: impl FnOnce()) -> Outcome {
    run_on_thread(bytes, Budget::PEER, slot_wait, JOIN_SLACK, image_check::check_with, started)
}

#[cfg(test)]
fn run_bounded_with(bytes: &[u8], budget: Budget) -> Outcome {
    run_on_thread(bytes, budget, SLOT_WAIT, JOIN_SLACK, image_check::check_with, || {})
}

fn run_on_thread(
    bytes: &[u8],
    budget: Budget,
    slot_wait: Duration,
    slack: Duration,
    check: fn(&[u8], &Budget) -> Result<Facts, Refusal>,
    started: impl FnOnce(),
) -> Outcome {
    match run_job(bytes, budget, slot_wait, slack, check, started) {
        Ran::Done(Ok(facts)) => Outcome::Pass(facts),
        Ran::Done(Err(refusal)) => Outcome::Refused(refusal),
        Ran::Busy => Outcome::Busy,
    }
}

/// How a bounded job on peer bytes ended.
enum Ran<T> {
    Done(Result<T, Refusal>),
    /// No slot or no thread.
    Busy,
}

/// Any work on peer bytes under the check's own bounds: one of the [`MAX_RUNNING`]
/// slots, a thread of its own, and a caller that stops waiting at `budget.max_time`.
/// `started` runs once the slot is taken (the caller's mark), never when there is none.
fn run_job<T: Send + 'static>(
    bytes: &[u8],
    budget: Budget,
    slot_wait: Duration,
    slack: Duration,
    job: fn(&[u8], &Budget) -> Result<T, Refusal>,
    started: impl FnOnce(),
) -> Ran<T> {
    let Some(slot) = Slot::take(slot_wait) else {
        return Ran::Busy;
    };
    started();
    let owned = bytes.to_vec();
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("image-check".into()).spawn(move || {
        let _slot = slot;
        let _ = tx.send(job(&owned, &budget));
    });
    if spawned.is_err() {
        return Ran::Busy;
    }
    match rx.recv_timeout(budget.max_time + slack) {
        Ok(done) => Ran::Done(done),
        Err(mpsc::RecvTimeoutError::Timeout) => Ran::Done(Err(Refusal::OverTime)),
        Err(mpsc::RecvTimeoutError::Disconnected) => Ran::Done(Err(Refusal::Panicked)),
    }
}

/// What a surface may do with an image now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Pass,
    Refused,
    /// Not judged yet (no slot, or another thread is checking these bytes): show the
    /// loading state, never the refusal, and re-read later.
    NotYet,
}

/// Stored verdict codes (`image_verdicts.ok`).
pub(crate) const CODE_REFUSED: i64 = 0;
pub(crate) const CODE_PASS: i64 = 1;
/// Written once a slot is taken, BEFORE a decode: a try the process died in (jetsam,
/// the low-memory killer, iOS ending a suspended app) is told from one under way.
pub(crate) const CODE_CHECKING: i64 = 2;
/// A wall-clock refusal, which depends on the device and its load: it holds a day,
/// then the bytes are checked again. Only deterministic refusals are kept for good.
pub(crate) const CODE_TIMED_OUT: i64 = 3;
/// The try after one the process died in.
pub(crate) const CODE_CHECKING_AGAIN: i64 = 4;
/// Two tries died: the bytes are refused for a day (the store never refreshes its stamp).
pub(crate) const CODE_DIED_TWICE: i64 = 5;
/// The one try after that day; dying in it refuses the bytes for good.
pub(crate) const CODE_LAST_TRY: i64 = 6;
const TIMED_OUT_HOLDS_MS: i64 = 24 * 60 * 60 * 1000;

/// Slot wait for a caller on Flutter's FFI pool: it must never park there.
pub(crate) const FFI_SLOT_WAIT: Duration = Duration::from_millis(250);

fn in_flight() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// What a kept row means for the next read.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Known(Verdict),
    /// Try again, writing this mark once a slot is taken.
    Try(i64),
    /// The try in this row died: keep this code, the bytes are refused.
    Stop(i64),
}

/// A kept row read before a new try. Tries the process died in walk CHECKING,
/// CHECKING_AGAIN, a day's hold, LAST_TRY, then a refusal for good: at most three
/// deaths per bytes, never a loop, and an OS kill never wedges them for good.
fn step(key: &str, code: i64, checked_at: i64) -> Step {
    let running = in_flight().lock().is_ok_and(|f| f.contains(key));
    let held = now_ms() - checked_at < TIMED_OUT_HOLDS_MS;
    match code {
        CODE_PASS => Step::Known(Verdict::Pass),
        CODE_REFUSED => Step::Known(Verdict::Refused),
        CODE_CHECKING | CODE_CHECKING_AGAIN | CODE_LAST_TRY if running => Step::Known(Verdict::NotYet),
        CODE_CHECKING => Step::Try(CODE_CHECKING_AGAIN),
        CODE_CHECKING_AGAIN => Step::Stop(CODE_DIED_TWICE),
        CODE_TIMED_OUT | CODE_DIED_TWICE if held => Step::Known(Verdict::Refused),
        CODE_DIED_TWICE => Step::Try(CODE_LAST_TRY),
        CODE_LAST_TRY => Step::Stop(CODE_REFUSED),
        _ => Step::Try(CODE_CHECKING),
    }
}

/// How a stored row reads now; `None` = check again.
fn read_row(hash: &str, code: i64, checked_at: i64) -> Option<Verdict> {
    match step(hash, code, checked_at) {
        Step::Known(v) => Some(v),
        Step::Try(_) => None,
        Step::Stop(_) => Some(Verdict::Refused),
    }
}

/// The verdict on `bytes`: a kept one, else a fresh check. `record(hash, Some(code))`
/// keeps a code; `None` forgets the row.
pub(crate) fn judge_with(
    bytes: &[u8],
    slot_wait: Duration,
    lookup: impl FnOnce(&str) -> Option<(i64, i64)>,
    mut record: impl FnMut(&str, Option<i64>),
) -> Verdict {
    let hash = digest(bytes);
    let mut mark = CODE_CHECKING;
    if let Some((code, at)) = lookup(&hash) {
        match step(&hash, code, at) {
            Step::Known(v) => return v,
            Step::Try(m) => mark = m,
            Step::Stop(code) => {
                hollow_log!("[HOLLOW-SECURITY] Refused a peer image {}: its checks never finished", &hash[..12]);
                record(&hash, Some(code));
                return Verdict::Refused;
            }
        }
    }
    if !in_flight().lock().is_ok_and(|mut f| f.insert(hash.clone())) {
        return Verdict::NotYet;
    }
    let outcome = run_marked(bytes, slot_wait, || record(&hash, Some(mark)));
    let verdict = match outcome {
        Outcome::Pass(_) => {
            record(&hash, Some(CODE_PASS));
            Verdict::Pass
        }
        Outcome::Refused(why) => {
            hollow_log!("[HOLLOW-SECURITY] Refused a peer image {}: it {why}", &hash[..12]);
            let code = if why == Refusal::OverTime { CODE_TIMED_OUT } else { CODE_REFUSED };
            record(&hash, Some(code));
            Verdict::Refused
        }
        // No slot: no mark was written, the row says what it said.
        Outcome::Busy => Verdict::NotYet,
    };
    if let Ok(mut f) = in_flight().lock() {
        f.remove(&hash);
    }
    verdict
}

/// [`judge_with`] against a store this caller holds.
pub(crate) fn judge_in(store: &MessageStore, bytes: &[u8], slot_wait: Duration) -> Verdict {
    judge_with(bytes, slot_wait, |h| store.image_verdict(h, RULE), |h, code| match code {
        Some(code) => {
            let _ = store.record_image_verdict(h, code, RULE);
        }
        None => store.forget_image_verdict(h),
    })
}

/// [`judge_with`] against the app's shared store, locked only around the lookup and
/// the record, never across the decode. The caller must not hold that lock.
pub(crate) fn judge_shared(bytes: &[u8], slot_wait: Duration) -> Verdict {
    let store = crate::api::storage::get_store();
    judge_with(
        bytes,
        slot_wait,
        |h| store.lock().ok()?.as_ref()?.image_verdict(h, RULE),
        |h, code| {
            if let Ok(guard) = store.lock()
                && let Some(ms) = guard.as_ref()
            {
                match code {
                    Some(code) => {
                        let _ = ms.record_image_verdict(h, code, RULE);
                    }
                    None => ms.forget_image_verdict(h),
                }
            }
        },
    )
}

/// Whether a stored verdict refuses `hash` now, without decoding anything.
pub(crate) fn is_refused(store: &MessageStore, hash: &str) -> bool {
    store
        .image_verdict(hash, RULE)
        .and_then(|(code, at)| read_row(hash, code, at))
        == Some(Verdict::Refused)
}

/// The verdict for a caller on Flutter's FFI pool: a short slot wait, and when that
/// is not enough, a check on a thread of our own that tells Dart to re-read.
pub(crate) fn judge_for_ffi(bytes: &[u8]) -> Verdict {
    let verdict = judge_shared(bytes, FFI_SLOT_WAIT);
    if verdict == Verdict::NotYet {
        recheck_later(bytes.to_vec());
    }
    verdict
}

fn rechecking() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

fn recheck_later(bytes: Vec<u8>) {
    let hash = digest(&bytes);
    if !rechecking().lock().is_ok_and(|mut r| r.insert(hash.clone())) {
        return;
    }
    let ours = hash.clone();
    let spawned = std::thread::Builder::new().name("image-recheck".into()).spawn(move || {
        let hash = ours;
        let deadline = std::time::Instant::now() + SLOT_WAIT + Budget::PEER.max_time;
        while judge_shared(&bytes, SLOT_WAIT) == Verdict::NotYet && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(500));
        }
        if let Ok(mut r) = rechecking().lock() {
            r.remove(&hash);
        }
        let _ = crate::api::network::send_node_command(crate::node::NodeCommand::ImagesRechecked { hashes: vec![hash] });
    });
    if spawned.is_err()
        && let Ok(mut r) = rechecking().lock()
    {
        r.remove(&hash);
    }
}

/// `image_verdicts` version of a notification icon render. Its row is keyed by
/// [`icon_key`], so it never replaces the check's own row for the same bytes.
pub(crate) const ICON_RULE: i64 = 1;
/// How long a caller waits on one icon render.
const ICON_MAX_TIME: Duration = Duration::from_secs(10);
/// Icons kept in memory by the avatar's digest: every banner reads its profile again.
const ICON_CACHE_MAX: usize = 32;

/// The `image_verdicts` key of the icon render of the bytes hashing to `hash`.
pub(crate) fn icon_key(hash: &str) -> String {
    format!("icon1:{hash}")
}

/// `(digest, icon)`, least recently used first.
type IconCache = Mutex<std::collections::VecDeque<(String, Vec<u8>)>>;

fn icon_cache() -> &'static IconCache {
    static CACHE: OnceLock<IconCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cached_icon(hash: &str) -> Option<Vec<u8>> {
    let mut cache = icon_cache().lock().ok()?;
    let at = cache.iter().position(|(h, _)| h == hash)?;
    let hit = cache.remove(at)?;
    let icon = hit.1.clone();
    cache.push_back(hit);
    Some(icon)
}

fn keep_icon(hash: &str, icon: &[u8]) {
    if let Ok(mut cache) = icon_cache().lock() {
        cache.retain(|(h, _)| h != hash);
        cache.push_back((hash.to_string(), icon.to_vec()));
        while cache.len() > ICON_CACHE_MAX {
            cache.pop_front();
        }
    }
}

fn render_icon(bytes: &[u8], _: &Budget) -> Result<Vec<u8>, Refusal> {
    super::image_convert::notification_icon(bytes).ok_or_else(|| Refusal::Undecodable("no notification icon".into()))
}

/// How a notification icon read ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Icon {
    /// Our PNG of the checked still.
    Drawn(Vec<u8>),
    /// No icon for these bytes: none, refused, undecodable, or renders the process kept
    /// dying in.
    None,
    /// Not drawn yet (no slot, or these bytes are being checked or drawn now): a surface
    /// that keeps an icon keeps its last one and asks again.
    Pending,
    /// Still the avatar the caller's icon was drawn from, and it still passes: that icon
    /// stands and nothing was drawn.
    Unchanged,
}

impl Icon {
    pub(crate) fn drawn(self) -> Option<Vec<u8>> {
        match self {
            Icon::Drawn(icon) => Some(icon),
            _ => None,
        }
    }
}

/// Our notification icon of `bytes`, which the check already passed: from memory, else
/// rendered in the check's slots and deadline, walking the same ladder as the check
/// ([`step`]) for renders the process died in. Drawn once already = no death mark over
/// that row, a redraw only refreshes it.
fn icon_with(
    bytes: &[u8],
    slot_wait: Duration,
    lookup: impl FnOnce(&str) -> Option<(i64, i64)>,
    mut record: impl FnMut(&str, Option<i64>),
) -> Icon {
    let hash = digest(bytes);
    if let Some(icon) = cached_icon(&hash) {
        return Icon::Drawn(icon);
    }
    let key = icon_key(&hash);
    let mut mark = Some(CODE_CHECKING);
    if let Some((code, at)) = lookup(&key) {
        match step(&key, code, at) {
            Step::Known(Verdict::Pass) => mark = None,
            Step::Known(Verdict::Refused) => return Icon::None,
            Step::Known(Verdict::NotYet) => return Icon::Pending,
            Step::Try(m) => mark = Some(m),
            Step::Stop(code) => {
                hollow_log!("[HOLLOW-SECURITY] No notification icon for {}: its renders never finished", &hash[..12]);
                record(&key, Some(code));
                return Icon::None;
            }
        }
    }
    if !in_flight().lock().is_ok_and(|mut f| f.insert(key.clone())) {
        return Icon::Pending;
    }
    let budget = Budget { max_time: ICON_MAX_TIME, ..Budget::PEER };
    let ran = run_job(bytes, budget, slot_wait, JOIN_SLACK, render_icon, || {
        if let Some(m) = mark {
            record(&key, Some(m));
        }
    });
    let icon = match ran {
        Ran::Done(Ok(icon)) => {
            if mark.is_some() {
                record(&key, Some(CODE_PASS));
            }
            keep_icon(&hash, &icon);
            Icon::Drawn(icon)
        }
        Ran::Done(Err(why)) => {
            hollow_log!("[HOLLOW-SECURITY] No notification icon for {}: it {why}", &hash[..12]);
            record(&key, Some(if why == Refusal::OverTime { CODE_TIMED_OUT } else { CODE_REFUSED }));
            Icon::None
        }
        // No slot: no mark was written, the row says what it said.
        Ran::Busy => Icon::Pending,
    };
    if let Ok(mut f) = in_flight().lock() {
        f.remove(&key);
    }
    icon
}

/// The avatar `bytes` as an OS notification may carry them, against a store this
/// caller holds: the check first, then our PNG ([`super::image_convert::notification_icon`]).
pub(crate) fn notification_icon_in(store: &MessageStore, bytes: &[u8], slot_wait: Duration) -> Icon {
    match judge_in(store, bytes, slot_wait) {
        Verdict::Pass => {}
        Verdict::Refused => return Icon::None,
        Verdict::NotYet => return Icon::Pending,
    }
    icon_with(bytes, slot_wait, |k| store.image_verdict(k, ICON_RULE), |k, code| match code {
        Some(code) => {
            let _ = store.record_image_verdict(k, code, ICON_RULE);
        }
        None => store.forget_image_verdict(k),
    })
}

/// [`icon_with`] against the app's shared store, locked only around each lookup and
/// record, never across a decode.
fn icon_shared(bytes: &[u8], slot_wait: Duration) -> Icon {
    let store = crate::api::storage::get_store();
    icon_with(
        bytes,
        slot_wait,
        |k| store.lock().ok()?.as_ref()?.image_verdict(k, ICON_RULE),
        |k, code| {
            if let Ok(guard) = store.lock()
                && let Some(ms) = guard.as_ref()
            {
                match code {
                    Some(code) => {
                        let _ = ms.record_image_verdict(k, code, ICON_RULE);
                    }
                    None => ms.forget_image_verdict(k),
                }
            }
        },
    )
}

/// [`notification_icon_in`] against the app's shared store, from Flutter's FFI pool;
/// `drawn_from` = the digest of the avatar the caller's own icon was drawn from. A
/// pending icon is drawn on a thread of our own, so the caller's next read finds it.
pub(crate) fn notification_icon_shared(bytes: &[u8], drawn_from: Option<&str>) -> Icon {
    let icon = match judge_for_ffi(bytes) {
        Verdict::Pass if drawn_from == Some(digest(bytes).as_str()) => Icon::Unchanged,
        Verdict::Pass => icon_shared(bytes, FFI_SLOT_WAIT),
        Verdict::Refused => Icon::None,
        Verdict::NotYet => Icon::Pending,
    };
    if icon == Icon::Pending {
        draw_later(bytes.to_vec());
    }
    icon
}

/// Background icon draws at once: each waits for a slot, and the slots bound the work.
const ICON_DRAWS_MAX: usize = 4;

fn drawing() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(Default::default)
}

/// Checks and draws `bytes` on a thread of our own with the background slot wait, the
/// icon kept in memory. Past [`ICON_DRAWS_MAX`] nothing starts: the caller asks again.
fn draw_later(bytes: Vec<u8>) {
    let hash = digest(&bytes);
    if !drawing().lock().is_ok_and(|mut d| d.len() < ICON_DRAWS_MAX && d.insert(hash.clone())) {
        return;
    }
    let ours = hash.clone();
    let spawned = std::thread::Builder::new().name("icon-draw".into()).spawn(move || {
        let deadline = std::time::Instant::now() + SLOT_WAIT + Budget::PEER.max_time + ICON_MAX_TIME;
        loop {
            let pending = match judge_shared(&bytes, SLOT_WAIT) {
                Verdict::Pass => icon_shared(&bytes, SLOT_WAIT) == Icon::Pending,
                Verdict::Refused => false,
                Verdict::NotYet => true,
            };
            if !pending || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if let Ok(mut d) = drawing().lock() {
            d.remove(&ours);
        }
    });
    if spawned.is_err()
        && let Ok(mut d) = drawing().lock()
    {
        d.remove(&hash);
    }
}

/// `bytes` when they pass, else `None` (refused or not judged yet): the shape of
/// every optional image field crossing to Dart.
pub(crate) fn shown(bytes: Option<Vec<u8>>) -> Option<Vec<u8>> {
    bytes.filter(|b| judge_for_ffi(b) == Verdict::Pass)
}

/// A rail blob as Dart may paint it: `None` = not held yet or not judged yet (a
/// re-check event follows), `Some(empty)` = the image check refused it (show the
/// fallback, never pull again), else the stored bytes unchanged, which passed.
pub(crate) fn rail_blob_shown(hash: &str) -> Result<Option<Vec<u8>>, String> {
    let store = crate::api::storage::get_store();
    let (bytes, refused) = {
        let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let ms = guard.as_ref().ok_or("Message store is not open")?;
        (ms.load_emote_blob(hash)?, is_refused(ms, hash))
    };
    Ok(match bytes {
        None if refused => Some(Vec::new()),
        None => None,
        Some(b) => match judge_for_ffi(&b) {
            Verdict::Pass => Some(b),
            Verdict::Refused => Some(Vec::new()),
            Verdict::NotYet => None,
        },
    })
}

/// A guest event with every stranger image checked, inside one budget for the whole
/// event: what is not judged in time leaves as `None`. Runs off the node loop and
/// off the event forwarder, so a page of hostile avatars delays only itself.
pub(crate) fn guest_event_checked(event: crate::node::NetworkEvent) -> crate::node::NetworkEvent {
    use crate::node::NetworkEvent as E;
    let deadline = std::time::Instant::now() + GUEST_EVENT_BUDGET;
    let check = |bytes: Option<Vec<u8>>| {
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        bytes.filter(|b| !wait.is_zero() && judge_shared(b, wait) == Verdict::Pass)
    };
    match event {
        E::PublicChannelListReceived { server_id, server_name, channels, server_avatar, server_banner_thumb } => {
            E::PublicChannelListReceived {
                server_id,
                server_name,
                channels,
                server_avatar: check(server_avatar),
                server_banner_thumb: check(server_banner_thumb),
            }
        }
        E::PublicChannelSyncReceived { server_id, channel_id, messages, has_more, mut sender_profiles } => {
            for profile in &mut sender_profiles {
                profile.avatar = check(profile.avatar.take());
            }
            E::PublicChannelSyncReceived { server_id, channel_id, messages, has_more, sender_profiles }
        }
        other => other,
    }
}

/// What checking one guest event's images may take before the rest go out unpainted.
const GUEST_EVENT_BUDGET: Duration = Duration::from_secs(20);

/// Emit a guest event once its images are checked, from a task of its own.
pub(crate) fn emit_guest_event(event_tx: &tokio::sync::mpsc::Sender<crate::node::NetworkEvent>, event: crate::node::NetworkEvent) {
    let tx = event_tx.clone();
    tokio::spawn(async move {
        if let Ok(event) = tokio::task::spawn_blocking(move || guest_event_checked(event)).await {
            let _ = tx.send(event).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 30, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn a_decoder_that_outlasts_the_deadline_is_a_refusal_not_a_wait() {
        let mut slow = Budget::PEER;
        slow.max_time = Duration::ZERO;
        let gif = {
            let mut out = Vec::new();
            {
                let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
                for _ in 0..3 {
                    enc.encode_frame(image::Frame::new(image::RgbaImage::new(8, 8))).unwrap();
                }
            }
            out
        };
        assert_eq!(run_bounded_with(&gif, slow), Outcome::Refused(Refusal::OverTime));
        assert!(matches!(run_bounded(&png(4, 4), SLOT_WAIT), Outcome::Pass(_)));
    }

    /// A decoder stuck inside one frame never answers: the caller gives up at the
    /// deadline and calls it a refusal, it never waits on the thread.
    #[test]
    fn a_decoder_that_never_returns_is_a_refusal_at_the_deadline() {
        fn stuck(_: &[u8], _: &Budget) -> Result<Facts, Refusal> {
            std::thread::sleep(Duration::from_secs(3));
            Err(Refusal::Empty)
        }
        let mut budget = Budget::PEER;
        budget.max_time = Duration::from_millis(50);
        let started = std::time::Instant::now();
        let outcome = run_on_thread(&png(2, 2), budget, SLOT_WAIT, Duration::from_millis(100), stuck, || {});
        assert_eq!(outcome, Outcome::Refused(Refusal::OverTime));
        assert!(started.elapsed() < Duration::from_secs(2), "the caller waited on the thread");
    }

    /// A kept verdict answers without decoding; a fresh one is kept either way, and a
    /// provisional "checking" row is written before the decode starts.
    #[test]
    fn a_verdict_is_kept_and_reused() {
        let good = png(6, 6);
        let mut bad = good.clone();
        bad.truncate(30);

        let mut kept: Vec<(String, Option<i64>)> = Vec::new();
        let mut keep = |h: &str, c: Option<i64>| kept.push((h.to_string(), c));
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| None, &mut keep), Verdict::Pass);
        assert_eq!(judge_with(&bad, SLOT_WAIT, |_| None, &mut keep), Verdict::Refused);
        assert_eq!(
            kept,
            vec![
                (digest(&good), Some(CODE_CHECKING)),
                (digest(&good), Some(CODE_PASS)),
                (digest(&bad), Some(CODE_CHECKING)),
                (digest(&bad), Some(CODE_REFUSED)),
            ]
        );

        // The kept answer wins over the bytes, so nothing is decoded twice.
        let no_record = |_: &str, _: Option<i64>| panic!("a hit records nothing");
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_REFUSED, now_ms())), no_record), Verdict::Refused);
        assert_eq!(judge_with(&bad, SLOT_WAIT, |_| Some((CODE_PASS, now_ms())), no_record), Verdict::Pass);
    }

    /// A check the process died in (an OOM, or iOS ending a suspended app) is checked
    /// once more, never refused for good on one death.
    #[test]
    fn a_check_cut_short_once_is_checked_again() {
        let good = png(5, 5);
        let mut kept = Vec::new();
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_CHECKING, 1)), |_, c| kept.push(c)), Verdict::Pass);
        assert_eq!(kept, vec![Some(CODE_CHECKING_AGAIN), Some(CODE_PASS)]);
    }

    /// Two deaths hold the bytes off a day (the AR-28 crash-loop bound); after it, one
    /// last try, and a third death refuses them for good.
    #[test]
    fn a_check_cut_short_twice_waits_a_day() {
        let good = png(5, 6);
        let mut kept = Vec::new();
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_CHECKING_AGAIN, 1)), |_, c| kept.push(c)), Verdict::Refused);
        assert_eq!(kept, vec![Some(CODE_DIED_TWICE)]);
        let no_record = |_: &str, _: Option<i64>| panic!("a held row records nothing");
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_DIED_TWICE, now_ms())), no_record), Verdict::Refused);
        kept.clear();
        let over = now_ms() - TIMED_OUT_HOLDS_MS - 1;
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_DIED_TWICE, over)), |_, c| kept.push(c)), Verdict::Pass);
        assert_eq!(kept, vec![Some(CODE_LAST_TRY), Some(CODE_PASS)], "the try after the day is the last");
    }

    #[test]
    fn a_third_cut_short_check_is_refused_for_good() {
        let good = png(5, 7);
        let mut kept = Vec::new();
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_LAST_TRY, 1)), |_, c| kept.push(c)), Verdict::Refused);
        assert_eq!(kept, vec![Some(CODE_REFUSED)]);
    }

    /// A check under way in this process is "not yet" at every rung.
    #[test]
    fn a_check_under_way_is_not_yet() {
        let good = png(5, 8);
        let hash = digest(&good);
        in_flight().lock().unwrap().insert(hash.clone());
        let no_record = |_: &str, _: Option<i64>| panic!("a check under way keeps its row");
        let seen: Vec<Verdict> = [CODE_CHECKING, CODE_CHECKING_AGAIN, CODE_LAST_TRY]
            .into_iter()
            .map(|c| judge_with(&good, SLOT_WAIT, |_| Some((c, now_ms())), no_record))
            .collect();
        in_flight().lock().unwrap().remove(&hash);
        assert_eq!(seen, vec![Verdict::NotYet; 3]);
    }

    /// The store's recency touch never moves a hold's stamp, so a day's hold ends.
    #[test]
    fn a_died_twice_hold_is_not_refreshed_by_reading_it() {
        let store = MessageStore::open(":memory:", &"cd".repeat(32)).unwrap();
        let good = png(5, 9);
        let hash = digest(&good);
        store.record_image_verdict(&hash, CODE_DIED_TWICE, RULE).unwrap();
        let over = now_ms() - TIMED_OUT_HOLDS_MS - 1;
        store.backdate_image_verdict_for_test(&hash, over);
        assert_eq!(store.image_verdict(&hash, RULE), Some((CODE_DIED_TWICE, over)));
        assert_eq!(store.image_verdict(&hash, RULE), Some((CODE_DIED_TWICE, over)), "the read kept the stamp");
        assert_eq!(judge_in(&store, &good, SLOT_WAIT), Verdict::Pass);
    }

    /// A wall-clock refusal holds a day, then the bytes are checked again.
    #[test]
    fn a_timed_out_refusal_expires() {
        let good = png(4, 3);
        let no_record = |_: &str, _: Option<i64>| panic!("a fresh timeout records nothing");
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_TIMED_OUT, now_ms())), no_record), Verdict::Refused);
        let mut kept = Vec::new();
        let stale = now_ms() - TIMED_OUT_HOLDS_MS - 1;
        assert_eq!(judge_with(&good, SLOT_WAIT, |_| Some((CODE_TIMED_OUT, stale)), |_, c| kept.push(c)), Verdict::Pass);
        assert_eq!(kept, vec![Some(CODE_CHECKING), Some(CODE_PASS)]);
    }

    /// No slot is not a refusal: nothing is kept and the surface shows "not yet".
    #[test]
    fn a_busy_check_is_not_yet_and_keeps_nothing() {
        // Holds every slot: never beside a test that needs one within the FFI wait.
        let _l = crate::api::storage::store_test_lock();
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        assert_eq!(held.len(), MAX_RUNNING);
        let mut kept = Vec::new();
        let v = judge_with(&png(3, 7), Duration::from_millis(20), |_| None, |_, c| kept.push(c));
        drop(held);
        assert_eq!(v, Verdict::NotYet);
        assert!(kept.is_empty(), "no slot, no mark: {kept:?}");
    }

    /// A caller on Flutter's FFI pool waits a moment for a slot, never the minute a
    /// background caller may: it gets "not yet" and a re-check follows.
    #[test]
    fn an_ffi_caller_never_parks_waiting_for_a_slot() {
        // Holds every slot: never beside a test that needs one within the FFI wait.
        let _l = crate::api::storage::store_test_lock();
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        let started = std::time::Instant::now();
        let v = judge_for_ffi(&png(9, 2));
        let waited = started.elapsed();
        drop(held);
        assert_eq!(v, Verdict::NotYet);
        assert!(waited < Duration::from_secs(2), "an FFI caller waited {waited:?} for a slot");
    }

    #[test]
    fn verdicts_persist_per_rule_in_the_store() {
        let store = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let bad = b"\x89PNG\r\n\x1a\nnot really".to_vec();
        assert_eq!(judge_in(&store, &bad, SLOT_WAIT), Verdict::Refused);
        assert_eq!(store.image_verdict(&digest(&bad), RULE).map(|r| r.0), Some(CODE_REFUSED));
        assert_eq!(store.image_verdict(&digest(&bad), RULE + 1), None, "another rule checks again");
        assert!(is_refused(&store, &digest(&bad)));
        let good = png(3, 3);
        assert_eq!(judge_in(&store, &good, SLOT_WAIT), Verdict::Pass);
        assert_eq!(store.image_verdict(&digest(&good), RULE).map(|r| r.0), Some(CODE_PASS));
        store.forget_image_verdict(&digest(&good));
        assert_eq!(store.image_verdict(&digest(&good), RULE), None);
    }
}

/// Each Dart crossing on its own: an undecodable image never crosses, a valid one
/// crosses byte-identical. Kept apart per crossing so a mutation at any one fails here.
#[cfg(test)]
mod crossing_tests {
    use super::*;
    use crate::api::storage::{set_test_store, store_test_lock};

    fn good() -> Vec<u8> {
        let img = image::RgbaImage::from_fn(12, 9, |x, y| image::Rgba([x as u8 * 20, y as u8 * 25, 90, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// A PNG whose header and size are in order and whose pixel data is not.
    fn bad() -> Vec<u8> {
        let mut b = good();
        let n = b.len();
        for x in &mut b[45..n - 16] {
            *x = 0x5A;
        }
        assert!(image_check::check(&b).is_err());
        b
    }

    fn fresh_store() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).unwrap()
    }

    fn profile_with(store: &MessageStore, peer: &str, avatar: &[u8], banner: &[u8]) {
        store
            .save_profile(peer, "P", "", "", 1, Some(avatar), Some(banner), "", None, None, None, None, None, None, None)
            .unwrap();
    }

    #[test]
    fn a_rail_blob_crosses_only_after_the_check() {
        let _l = store_test_lock();
        let store = fresh_store();
        let (good, bad) = (good(), bad());
        let (gh, bh) = (digest(&good), digest(&bad));
        // Stored before 0.13 or by a local path: never checked at receipt.
        store.save_asset_blob(&gh, &good, false, "emote").unwrap();
        store.save_asset_blob(&bh, &bad, false, "sticker").unwrap();
        set_test_store(store);

        assert_eq!(crate::api::emotes::get_emote_bytes(gh.clone()).unwrap(), Some(good));
        assert_eq!(crate::api::emotes::get_emote_bytes(bh.clone()).unwrap(), Some(Vec::new()), "refused = empty");
        assert_eq!(crate::api::emotes::get_emote_bytes("c".repeat(64)).unwrap(), None, "unknown = pull it");

        // The lazy verdict is kept, so the asker never pulls the refused hash.
        let guard = get_store_for_test();
        let ms = guard.as_ref().unwrap();
        assert_eq!(ms.image_verdict(&bh, RULE).map(|r| r.0), Some(CODE_REFUSED));
        assert_eq!(ms.image_verdict(&gh, RULE).map(|r| r.0), Some(CODE_PASS));
    }

    #[test]
    fn a_refused_hash_we_never_cached_crosses_as_refused() {
        let _l = store_test_lock();
        let store = fresh_store();
        let h = "d".repeat(64);
        store.record_image_verdict(&h, CODE_REFUSED, RULE).unwrap();
        set_test_store(store);
        assert_eq!(crate::api::emotes::get_emote_bytes(h).unwrap(), Some(Vec::new()));
    }

    #[test]
    fn a_profile_still_crosses_only_after_the_check() {
        let _l = store_test_lock();
        let store = fresh_store();
        profile_with(&store, "bad-peer", &bad(), &bad());
        profile_with(&store, "good-peer", &good(), &good());
        set_test_store(store);

        use crate::api::storage::{get_avatar, get_banner, get_profile, get_all_profiles};
        assert_eq!(get_avatar("bad-peer".into()).unwrap(), None);
        assert_eq!(get_banner("bad-peer".into()).unwrap(), None);
        let p = get_profile("bad-peer".into()).unwrap().unwrap();
        assert!(p.avatar_bytes.is_none() && p.banner_bytes.is_none());
        assert!(get_all_profiles().unwrap().iter().filter(|p| p.peer_id == "bad-peer").all(|p| p.avatar_bytes.is_none() && p.banner_bytes.is_none()));

        assert_eq!(get_avatar("good-peer".into()).unwrap(), Some(good()));
        assert_eq!(get_banner("good-peer".into()).unwrap(), Some(good()));
        let p = get_profile("good-peer".into()).unwrap().unwrap();
        assert_eq!((p.avatar_bytes, p.banner_bytes), (Some(good()), Some(good())));
    }

    #[test]
    fn an_overlay_image_crosses_only_after_the_check() {
        let _l = store_test_lock();
        let store = fresh_store();
        let (good, bad) = (good(), bad());
        store.save_overlay_blob(&digest(&good), &good, false).unwrap();
        store.save_overlay_blob(&digest(&bad), &bad, false).unwrap();
        set_test_store(store);
        assert_eq!(crate::api::overlay::overlay_image_bytes(digest(&bad)), None);
        assert_eq!(crate::api::overlay::overlay_image_bytes(digest(&good)), Some(good));
    }

    #[test]
    fn a_showcase_image_crosses_only_after_the_check() {
        let _l = store_test_lock();
        let store = fresh_store();
        let (good, bad) = (good(), bad());
        let bundle = crate::api::showcase::encode_asset_bundle(&[(digest(&good), good.clone()), (digest(&bad), bad)]);
        store
            .save_profile("p", "P", "", "", 1, None, None, "", None, Some(&bundle), None, None, None, None, None)
            .unwrap();
        set_test_store(store);
        let shown = crate::api::showcase::get_showcase_assets("p".into()).unwrap();
        assert_eq!(shown.len(), 1, "the refused image is left out");
        assert_eq!(shown[0].bytes, good);
    }

    #[test]
    fn an_attachment_crosses_only_after_the_check() {
        let _l = store_test_lock();
        set_test_store(fresh_store());
        let dir = crate::test_tmp::tempdir().unwrap();
        let (gp, bp) = (dir.path().join("good.png"), dir.path().join("bad.png"));
        std::fs::write(&gp, good()).unwrap();
        std::fs::write(&bp, bad()).unwrap();
        let read = |p: &std::path::Path| crate::api::at_rest::read_at_rest_image(p.to_string_lossy().into_owned());
        assert_eq!(read(&gp).unwrap(), good(), "a valid image passes unchanged");
        assert!(read(&bp).is_err(), "an undecodable image never reaches Dart");
    }

    #[test]
    fn a_strangers_images_on_a_guest_event_cross_only_after_the_check() {
        let _l = store_test_lock();
        set_test_store(fresh_store());
        let ev = crate::node::NetworkEvent::PublicChannelListReceived {
            server_id: "s".into(),
            server_name: "S".into(),
            channels: vec![],
            server_avatar: Some(bad()),
            server_banner_thumb: Some(good()),
        };
        match super::guest_event_checked(ev) {
            crate::node::NetworkEvent::PublicChannelListReceived { server_avatar, server_banner_thumb, .. } => {
                assert_eq!(server_avatar, None);
                assert_eq!(server_banner_thumb, Some(good()));
            }
            _ => unreachable!(),
        }
        let ev = crate::node::NetworkEvent::PublicChannelSyncReceived {
            server_id: "s".into(),
            channel_id: "c".into(),
            messages: vec![],
            has_more: false,
            sender_profiles: vec![
                crate::node::types::SyncSenderProfileFfi { peer_id: "a".into(), name: None, avatar: Some(bad()) },
                crate::node::types::SyncSenderProfileFfi { peer_id: "b".into(), name: None, avatar: Some(good()) },
            ],
        };
        match super::guest_event_checked(ev) {
            crate::node::NetworkEvent::PublicChannelSyncReceived { sender_profiles, .. } => {
                assert_eq!(sender_profiles[0].avatar, None);
                assert_eq!(sender_profiles[1].avatar, Some(good()));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_servers_icons_and_banner_cross_only_after_the_check() {
        use base64::Engine as _;
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        let _l = store_test_lock();
        let store = fresh_store();
        let (good, bad) = (good(), bad());
        let (gh, bh) = (digest(&good), digest(&bad));
        store.save_asset_blob(&gh, &good, false, "banner").unwrap();
        store.save_asset_blob(&bh, &bad, false, "avatar").unwrap();
        let hlc = HlcTimestamp { physical_ms: 1, counter: 0, actor: "o".into() };
        let set = |state: &mut crate::crdt::server_state::ServerState, k: &str, v: String| {
            state.settings.insert(k.into(), AdminLwwReg::new(v, hlc.clone(), 3));
        };
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        for (sid, still, banner, anim) in [("bad", b64(&bad), bh.clone(), bh.clone()), ("good", b64(&good), gh.clone(), gh.clone())] {
            let mut state = crate::crdt::server_state::ServerState::new(sid.into(), "S".into(), "o".into());
            set(&mut state, "server_avatar", still);
            set(&mut state, "server_banner", banner);
            set(&mut state, "server_avatar_anim", anim);
            store.save_server_state(sid, &serde_json::to_string(&state).unwrap()).unwrap();
        }
        set_test_store(store);

        use crate::api::crdt::{get_server_avatar, get_server_avatar_anim, get_server_banner};
        assert_eq!(get_server_avatar("bad".into()).unwrap(), None);
        assert_eq!(get_server_banner("bad".into()).unwrap().unwrap().bytes, Some(Vec::new()));
        assert_eq!(get_server_avatar_anim("bad".into()).unwrap().unwrap().bytes, Some(Vec::new()));
        assert_eq!(get_server_avatar("good".into()).unwrap(), Some(good.clone()));
        assert_eq!(get_server_banner("good".into()).unwrap().unwrap().bytes, Some(good.clone()));
        assert_eq!(get_server_avatar_anim("good".into()).unwrap().unwrap().bytes, Some(good));
    }

    #[test]
    fn a_notification_icon_crosses_only_after_the_check() {
        let store = fresh_store();
        profile_with(&store, "bad-peer", &bad(), &good());
        profile_with(&store, "good-peer", &good(), &good());
        assert_eq!(crate::api::network::push_profile_in_for_test(&store, "bad-peer"), None);
        assert!(crate::api::network::push_profile_in_for_test(&store, "good-peer").is_some());
    }

    /// A PNG of `w` x `h` whose bytes no other test uses (`seed`), in big flat blocks.
    fn own_png(seed: u8, w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([seed, (x / 512) as u8 * 30, (y / 512) as u8 * 30, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    /// Every banner reads its push profile again: a big avatar is decoded once, then the
    /// icon comes from memory.
    #[test]
    fn a_push_profile_does_not_decode_the_avatar_again_each_call() {
        let store = fresh_store();
        let avatar = own_png(201, 4096, 4096);
        profile_with(&store, "big", &avatar, &good());
        let first = crate::api::network::push_profile_in_for_test(&store, "big").expect("an icon");
        for _ in 0..5 {
            let t = std::time::Instant::now();
            let again = crate::api::network::push_profile_in_for_test(&store, "big");
            let took = t.elapsed();
            assert_eq!(again.as_ref(), Some(&first));
            assert!(took < Duration::from_millis(20), "a cached icon took {took:?}");
        }
    }

    /// A name-only read (a channel wake's sender, a hidden banner) touches no image.
    #[test]
    fn a_name_only_push_profile_decodes_nothing() {
        let store = fresh_store();
        let avatar = own_png(202, 40, 40);
        profile_with(&store, "named", &avatar, &good());
        let p = crate::api::network::push_name_in_for_test(&store, "named").expect("a profile");
        assert_eq!(p.display_name, "P");
        assert!(p.avatar_bytes.is_none());
        let hash = digest(&avatar);
        assert_eq!(store.image_verdict(&hash, RULE), None, "the check never ran");
        assert_eq!(store.image_verdict(&icon_key(&hash), ICON_RULE), None, "nor a render");
    }

    /// A render the process died in (iOS suspends and kills apps in the background) is
    /// tried once more, never wedged for good.
    #[test]
    fn an_icon_render_cut_short_once_is_drawn_again() {
        let avatar = own_png(203, 40, 40);
        let mut kept = Vec::new();
        let icon = icon_with(&avatar, SLOT_WAIT, |_| Some((CODE_CHECKING, 1)), |_, c| kept.push(c));
        assert!(matches!(icon, Icon::Drawn(_)), "got {icon:?}");
        assert_eq!(kept, vec![Some(CODE_CHECKING_AGAIN), Some(CODE_PASS)]);

        let store = fresh_store();
        let avatar = own_png(207, 40, 40);
        profile_with(&store, "p", &avatar, &good());
        assert_eq!(judge_in(&store, &avatar, SLOT_WAIT), Verdict::Pass);
        store.record_image_verdict(&icon_key(&digest(&avatar)), CODE_CHECKING, ICON_RULE).unwrap();
        assert!(crate::api::network::push_profile_in_for_test(&store, "p").is_some());
        assert_eq!(store.image_verdict(&icon_key(&digest(&avatar)), ICON_RULE).map(|r| r.0), Some(CODE_PASS));
    }

    /// Renders walk the check's ladder: two deaths hold the bytes off a day, the try
    /// after it is the last, and a third death means no icon for good.
    #[test]
    fn an_icon_render_cut_short_twice_waits_a_day() {
        let avatar = own_png(208, 40, 40);
        let mut kept = Vec::new();
        let icon = icon_with(&avatar, SLOT_WAIT, |_| Some((CODE_CHECKING_AGAIN, 1)), |_, c| kept.push(c));
        assert_eq!(icon, Icon::None);
        assert_eq!(kept, vec![Some(CODE_DIED_TWICE)]);

        kept.clear();
        let icon = icon_with(&avatar, SLOT_WAIT, |_| Some((CODE_DIED_TWICE, now_ms())), |_, c| kept.push(c));
        assert_eq!(icon, Icon::None, "held for the day");
        assert!(kept.is_empty());
        let over = now_ms() - TIMED_OUT_HOLDS_MS - 1;
        let icon = icon_with(&avatar, SLOT_WAIT, |_| Some((CODE_DIED_TWICE, over)), |_, c| kept.push(c));
        assert!(matches!(icon, Icon::Drawn(_)), "the day is over, got {icon:?}");
        assert_eq!(kept, vec![Some(CODE_LAST_TRY), Some(CODE_PASS)]);

        kept.clear();
        let icon = icon_with(&own_png(222, 40, 40), SLOT_WAIT, |_| Some((CODE_LAST_TRY, 1)), |_, c| kept.push(c));
        assert_eq!(icon, Icon::None);
        assert_eq!(kept, vec![Some(CODE_REFUSED)], "a third death is for good");
    }

    /// An icon drawn once never gets a death mark over its row: a redraw (the memory
    /// cache forgot it) writes nothing, and no slot leaves the row as it was.
    #[test]
    fn a_redraw_never_marks_over_a_drawn_icon() {
        let _l = store_test_lock();
        let mut kept = Vec::new();
        let icon = icon_with(&own_png(223, 40, 40), SLOT_WAIT, |_| Some((CODE_PASS, now_ms())), |_, c| kept.push(c));
        assert!(matches!(icon, Icon::Drawn(_)));
        assert!(kept.is_empty(), "{kept:?}");
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        let busy = icon_with(&own_png(224, 40, 40), Duration::from_millis(20), |_| Some((CODE_PASS, now_ms())), |_, c| {
            kept.push(c)
        });
        drop(held);
        assert_eq!(busy, Icon::Pending);
        assert!(kept.is_empty(), "the drawn row stays: {kept:?}");
    }

    /// A render another thread is running now is "not yet", never "no icon".
    #[test]
    fn an_icon_render_under_way_is_pending() {
        let avatar = own_png(209, 40, 40);
        let key = icon_key(&digest(&avatar));
        in_flight().lock().unwrap().insert(key.clone());
        let mut kept = Vec::new();
        let first = icon_with(&avatar, SLOT_WAIT, |_| Some((CODE_CHECKING, now_ms())), |_, c| kept.push(c));
        let again = icon_with(&avatar, SLOT_WAIT, |_| Some((CODE_CHECKING_AGAIN, now_ms())), |_, c| kept.push(c));
        in_flight().lock().unwrap().remove(&key);
        assert_eq!(first, Icon::Pending);
        assert_eq!(again, Icon::Pending);
        assert!(kept.is_empty(), "a render under way keeps its own row");
    }

    /// No slot is "not yet" and writes nothing: no mark goes down before a slot, so a
    /// retry's row keeps the death it counts.
    #[test]
    fn a_busy_icon_render_is_pending_and_writes_nothing() {
        // Holds every slot: never beside a test that needs one within the FFI wait.
        let _l = store_test_lock();
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        assert_eq!(held.len(), MAX_RUNNING);
        let (mut first, mut retry) = (Vec::new(), Vec::new());
        let a = icon_with(&own_png(210, 40, 40), Duration::from_millis(20), |_| None, |_, c| first.push(c));
        let b = icon_with(&own_png(211, 40, 40), Duration::from_millis(20), |_| Some((CODE_CHECKING, 1)), |_, c| {
            retry.push(c)
        });
        drop(held);
        assert_eq!((a, b), (Icon::Pending, Icon::Pending));
        assert!(first.is_empty(), "{first:?}");
        assert!(retry.is_empty(), "{retry:?}");
    }

    /// The hints pass hands back the digest its file was drawn from: an avatar that
    /// still hashes to it and passes is not drawn again, even with every slot busy.
    #[test]
    fn an_unchanged_avatar_is_not_drawn_again() {
        let _l = store_test_lock();
        let store = fresh_store();
        let avatar = own_png(225, 40, 40);
        let hash = digest(&avatar);
        profile_with(&store, "p", &avatar, &good());
        assert_eq!(judge_in(&store, &avatar, SLOT_WAIT), Verdict::Pass);
        set_test_store(store);
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        use crate::api::storage::get_notification_avatar;
        let same = get_notification_avatar("p".into(), Some(hash.clone())).unwrap();
        let other = get_notification_avatar("p".into(), Some("0".repeat(64))).unwrap();
        drop(held);
        assert!(same.unchanged && !same.pending && same.icon.is_none());
        assert_eq!(same.digest.as_deref(), Some(hash.as_str()));
        assert!(!other.unchanged && other.pending, "another avatar is drawn");
        wait_until("the draw ends", || !drawing().lock().unwrap().contains(&hash));
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The hints' FFI read with every slot busy: "pending", and the icon is drawn on a
    /// thread of ours once a slot frees, so the next read finds it.
    #[test]
    fn a_busy_notification_avatar_is_drawn_in_the_background() {
        let _l = store_test_lock();
        let store = fresh_store();
        let avatar = own_png(212, 40, 40);
        let hash = digest(&avatar);
        profile_with(&store, "p", &avatar, &good());
        assert_eq!(judge_in(&store, &avatar, SLOT_WAIT), Verdict::Pass);
        set_test_store(store);
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        let answer = crate::api::storage::get_notification_avatar("p".into(), None).unwrap();
        assert!(answer.pending);
        assert_eq!(answer.icon, None);
        assert_eq!(cached_icon(&hash), None);
        drop(held);
        wait_until("the icon is drawn in the background", || cached_icon(&hash).is_some());
        wait_until("the draw ends", || !drawing().lock().unwrap().contains(&hash));
        let answer = crate::api::storage::get_notification_avatar("p".into(), None).unwrap();
        assert!(!answer.pending);
        assert!(answer.icon.is_some_and(|i| i.starts_with(b"\x89PNG\r\n\x1a\n")));
    }

    /// An avatar the check has not judged yet is "pending" too, and drawn once judged.
    #[test]
    fn an_unchecked_notification_avatar_is_pending_then_drawn() {
        let _l = store_test_lock();
        let store = fresh_store();
        let avatar = own_png(213, 40, 40);
        let hash = digest(&avatar);
        profile_with(&store, "p", &avatar, &good());
        set_test_store(store);
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        let answer = crate::api::storage::get_notification_avatar("p".into(), None).unwrap();
        assert!(answer.pending, "not judged is not refused");
        drop(held);
        wait_until("judged and drawn in the background", || cached_icon(&hash).is_some());
        wait_until("the draw ends", || !drawing().lock().unwrap().contains(&hash));
        wait_until("the re-check ends", || !rechecking().lock().unwrap().contains(&hash));
    }

    /// Background draws are bounded: past the cap nothing more starts.
    #[test]
    fn background_icon_draws_are_bounded() {
        let _l = store_test_lock();
        let held: Vec<Slot> = (0..MAX_RUNNING).filter_map(|_| Slot::take(SLOT_WAIT)).collect();
        let avatars: Vec<Vec<u8>> = (0..ICON_DRAWS_MAX as u8 + 3).map(|i| own_png(214u8.wrapping_add(i), 8, 8)).collect();
        for a in &avatars {
            draw_later(a.clone());
        }
        let started = drawing().lock().unwrap().len();
        drop(held);
        assert_eq!(started, ICON_DRAWS_MAX);
        wait_until("every draw ends", || drawing().lock().unwrap().is_empty());
    }

    /// An icon render takes one of the check's slots: with none free there is no icon
    /// now and nothing is kept, and the next read renders it.
    #[test]
    fn a_notification_icon_waits_for_a_free_image_slot() {
        let store = fresh_store();
        let avatar = own_png(204, 40, 40);
        profile_with(&store, "p", &avatar, &good());
        assert_eq!(judge_in(&store, &avatar, SLOT_WAIT), Verdict::Pass);
        let held = (Slot::take(SLOT_WAIT).expect("a slot"), Slot::take(SLOT_WAIT).expect("a slot"));
        assert_eq!(crate::api::network::push_profile_in_for_test(&store, "p"), None);
        assert!(crate::api::network::push_profile_full_for_test(&store, "p").expect("a profile").avatar_pending);
        assert_eq!(store.image_verdict(&icon_key(&digest(&avatar)), ICON_RULE), None);
        drop(held);
        assert!(crate::api::network::push_profile_in_for_test(&store, "p").is_some());
        assert_eq!(store.image_verdict(&icon_key(&digest(&avatar)), ICON_RULE).map(|r| r.0), Some(CODE_PASS));
    }

    /// The iOS push hints file: our PNG of a checked avatar, nothing for a refused one.
    #[test]
    fn a_hints_avatar_is_our_png_never_the_peers_bytes() {
        let _l = store_test_lock();
        let store = fresh_store();
        let avatar = own_png(205, 60, 40);
        profile_with(&store, "bad-peer", &bad(), &good());
        profile_with(&store, "good-peer", &avatar, &good());
        // Decodable, but the check refused it: the gate alone keeps it off.
        let refused = own_png(206, 40, 40);
        profile_with(&store, "refused-peer", &refused, &good());
        store.record_image_verdict(&digest(&refused), CODE_REFUSED, RULE).unwrap();
        set_test_store(store);
        use crate::api::storage::get_notification_avatar;
        for refused in ["bad-peer", "refused-peer", "no-such-peer"] {
            let answer = get_notification_avatar(refused.into(), None).unwrap();
            assert_eq!(answer.icon, None, "{refused}");
            assert!(!answer.pending, "{refused}: a refusal is final, the old hint goes");
        }
        let answer = get_notification_avatar("good-peer".into(), None).unwrap();
        assert!(!answer.pending);
        let icon = answer.icon.expect("an icon");
        assert_ne!(icon, avatar);
        assert!(icon.starts_with(b"\x89PNG\r\n\x1a\n"));
        let drawn = image::load_from_memory_with_format(&icon, image::ImageFormat::Png).unwrap();
        assert_eq!((drawn.width(), drawn.height()), (40, 40));
    }

    /// The gate on its own: bytes our decoder reads but the check refused give no icon.
    #[test]
    fn a_refused_avatar_gives_no_notification_icon_even_when_it_decodes() {
        let store = fresh_store();
        profile_with(&store, "peer", &good(), &good());
        store.record_image_verdict(&digest(&good()), CODE_REFUSED, RULE).unwrap();
        assert_eq!(crate::api::network::push_profile_in_for_test(&store, "peer"), None);
    }

    /// Every OS draws a notification's icon with its own native decoder, so it gets a
    /// PNG we encoded from the checked avatar, never the bytes the peer sent.
    #[test]
    fn a_push_banner_icon_is_never_the_peers_encoded_bytes() {
        use image::{AnimationDecoder as _, Frame, ImageFormat, Rgba, RgbaImage};
        let encode = |img: &RgbaImage, f: ImageFormat| {
            let mut out = Vec::new();
            image::DynamicImage::ImageRgba8(img.clone())
                .to_rgb8()
                .write_to(&mut std::io::Cursor::new(&mut out), f)
                .unwrap();
            out
        };
        // Blue sides, green middle third: a square crop of its centre is mostly green.
        let wide = RgbaImage::from_fn(300, 200, |x, _| {
            if (100..200).contains(&x) { Rgba([0, 255, 0, 255]) } else { Rgba([0, 0, 255, 255]) }
        });
        let mut gif = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
            enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            for c in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                enc.encode_frame(Frame::new(RgbaImage::from_pixel(40, 40, Rgba(c)))).unwrap();
            }
        }
        assert_eq!(
            image::codecs::gif::GifDecoder::new(std::io::Cursor::new(&gif)).unwrap().into_frames().count(),
            2
        );
        let sources = [
            ("png", encode(&wide, ImageFormat::Png)),
            ("jpeg", encode(&wide, ImageFormat::Jpeg)),
            ("webp", encode(&wide, ImageFormat::WebP)),
            ("animated gif", gif),
        ];
        let store = fresh_store();
        for (what, avatar) in sources {
            assert_eq!(judge_in(&store, &avatar, SLOT_WAIT), Verdict::Pass, "{what}");
            profile_with(&store, what, &avatar, &good());
            let icon = crate::api::network::push_profile_in_for_test(&store, what)
                .unwrap_or_else(|| panic!("{what}: no icon"));
            assert_ne!(icon, avatar, "{what}: the peer's own bytes");
            assert!(icon.starts_with(b"\x89PNG\r\n\x1a\n"), "{what}: not a PNG");
            let drawn = image::load_from_memory_with_format(&icon, ImageFormat::Png).unwrap().to_rgba8();
            assert_eq!(drawn.width(), drawn.height(), "{what}: square");
            let mid = drawn.get_pixel(drawn.width() / 2, drawn.height() / 2).0;
            if what == "animated gif" {
                assert!(mid[0] > 200 && mid[2] < 50, "{what}: the first frame, got {mid:?}");
            } else {
                assert!(mid[1] > 200 && mid[2] < 60, "{what}: the centre kept, got {mid:?}");
            }
        }
    }

    fn get_store_for_test() -> std::sync::MutexGuard<'static, Option<MessageStore>> {
        crate::api::storage::get_store().lock().unwrap()
    }
}

