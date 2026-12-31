//! Files whose header is here and whose bytes will not come by themselves: those that came
//! before it and found no room, and those sent while our relay session was away.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::file_handler::{cut_stream_may_reask, file_of_stream, file_stream_id, may_be_looked_at};
use super::types::PendingFileStream;
use super::ws_stream_transfer::{file_stream_return_window, StreamKind, WsTransferState};

/// Files asked for again and not here yet, of one device: what a holder answers over the
/// relay at once (`file_serves::RELAY_PLACES_FOR_FILES`); one before 0.15.3 drops the rest.
const OPEN_PER_HOLDER: usize = 8;
/// The same over all holders, so an album from each of many does not fill our own session.
const OPEN_IN_ALL: usize = 24;
/// After this an ask keeps no other waiting: its holder took it and never sent the file.
const OPEN_AT_MOST: Duration = Duration::from_secs(150);
/// How long the files before it may keep one waiting: an album on a slow uplink takes
/// minutes, and nobody waits longer for one that was never sent.
const BEHIND_AT_MOST: Duration = Duration::from_secs(600);
/// Streams of one device we remember hearing.
const HEARD_PER_DEVICE: usize = 64;

/// How long a sender may be silent before a push somebody asked for is given up. The app
/// reports a data channel's bytes every two seconds, so a slow one is not silent.
fn silent_for_an_ask() -> Duration {
    file_stream_return_window() / 3
}

/// How long a silence must outlast the look that found it: a node that was busy looks before
/// it reads the bytes waiting for it.
fn silent_again_after() -> Duration {
    file_stream_return_window() / 30
}

/// Whether to ask for a held file again.
#[derive(PartialEq)]
enum Overdue {
    No,
    Silent,
    /// Its bytes cannot come any more.
    Now,
}

/// A stream a device sent us bytes of.
struct Heard {
    id: String,
    /// When the header of its file came, where we held it.
    header: Option<Instant>,
    /// When its last bytes did.
    at: Instant,
}

/// When the header of the file stream `id` from `device` carries came, where we hold it.
pub(crate) fn header_of_stream(pending: &HashMap<String, PendingFileStream>, id: &str, device: &str, us: &str) -> Option<Instant> {
    file_of_stream(pending, id, device, us).and_then(|fid| pending.get(&fid)).map(|p| p.since)
}

#[derive(Default)]
pub(crate) struct PushRepair {
    /// When our relay session last began or resumed.
    session_at: Option<Instant>,
    /// Our relay session is away: silence says nothing, and no ask could leave.
    away: bool,
    heard: HashMap<String, Vec<Heard>>,
    /// Files asked for again: from whom, and when.
    open: HashMap<String, (String, Instant)>,
    /// Files whose sender fell silent, since the look that found it.
    silent: HashMap<String, Instant>,
}

impl PushRepair {
    pub(crate) fn on_session(&mut self, now: Instant) {
        (self.session_at, self.away) = (Some(now), false);
    }

    pub(crate) fn on_session_away(&mut self) {
        self.away = true;
    }

    /// `device` sent us bytes of stream `id` at `at`; `header` finds when the header of its
    /// file came, where we hold it.
    pub(crate) fn heard(&mut self, device: &str, id: &str, header: impl FnOnce() -> Option<Instant>, at: Instant) {
        let heard = self.heard.entry(device.to_string()).or_default();
        if let Some(h) = heard.iter_mut().find(|h| h.id == id) {
            h.at = h.at.max(at);
            h.header = h.header.or_else(header);
            return;
        }
        if heard.len() >= HEARD_PER_DEVICE
            && let Some(quietest) = (0..heard.len()).min_by_key(|i| heard[*i].at)
        {
            heard.remove(quietest);
        }
        heard.push(Heard { id: id.to_string(), header: header(), at });
    }

    /// Hears the relay streams running to `us` by their latest chunk: only the first of
    /// each is told as it comes.
    pub(crate) fn hear_running(&mut self, streams: &HashMap<String, WsTransferState>, pending: &HashMap<String, PendingFileStream>, us: &str) {
        for s in streams.values().filter(|s| matches!(s.kind, StreamKind::File)) {
            self.heard(&s.sender, &s.id, || header_of_stream(pending, &s.id, &s.sender, us), s.last_frame_at);
        }
    }

    /// Whether the bytes of `p` may still come: something of its own, or of what its sender
    /// sends before it, came within `quiet`, or nothing could while our session was away.
    /// Every version starts its streams in the order of their headers, on either lane, so
    /// bytes of a later file say it was passed over.
    fn may_still_come(&self, p: &PendingFileStream, quiet: Duration, now: Instant) -> bool {
        let before = |h: &Option<Instant>| h.is_none_or(|h| h <= p.since);
        let last = self.heard.get(&p.sender).into_iter().flatten().filter(|h| before(&h.header)).map(|h| h.at).max();
        let ahead = last.is_some_and(|at| now.duration_since(at) < quiet) && now.duration_since(p.since) < BEHIND_AT_MOST;
        let listening = self.session_at.map_or(p.since, |at| at.max(p.since));
        self.away || ahead || now.duration_since(listening) < quiet
    }

    /// Somebody asks `from` for `file_id`: the sender of the header we hold of it, pushed or
    /// the answer to an ask, when that is whom they ask and it may still bring the file. The
    /// ask is kept then, and [`Self::due`] hands it out once those bytes can no longer come.
    /// `gone`: whether a device can no longer reach us; `bare`: whether a header was sent
    /// with no bytes behind it ([`pushed_without_bytes`]), which are for a view or a press.
    ///
    /// [`pushed_without_bytes`]: super::file_handler::pushed_without_bytes
    pub(crate) fn keep_ask(
        &self,
        pending: &mut HashMap<String, PendingFileStream>,
        file_id: &str,
        from: &str,
        gone: impl Fn(&str) -> bool,
        bare: impl Fn(&PendingFileStream) -> bool,
        now: Instant,
    ) -> Option<String> {
        let p = pending.get_mut(file_id)?;
        if p.stopped || p.lost || !super::resolver::same_identity(from, &p.sender) || bare(p) || gone(&p.sender) || !self.may_still_come(p, silent_for_an_ask(), now) {
            return None;
        }
        (p.pushed, p.soon, p.reasks) = (false, true, 0);
        Some(p.sender.clone())
    }

    /// The files to ask for again now, each as (file, the device it was coming from), the
    /// longest waiting first and no more than there is room for. `asking`: whether an ask of
    /// ours for a file is still without its answer. Never one a storage node fills here, and a
    /// kept ask nobody tapped for only while its channel is on screen.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn due<T>(
        &mut self,
        pending: &HashMap<String, PendingFileStream>,
        streams: &HashMap<String, T>,
        us: &str,
        gone: impl Fn(&str) -> bool,
        bare: impl Fn(&PendingFileStream) -> bool,
        asking: impl Fn(&str) -> bool,
        now: Instant,
    ) -> Vec<(String, String)> {
        if self.away {
            return Vec::new();
        }
        let window = file_stream_return_window();
        self.heard.retain(|_, heard| {
            heard.retain(|h| now.duration_since(h.at) < window);
            !heard.is_empty()
        });
        // Landed, refused, or asked for by a person since: none of these is ours to wait for.
        self.open.retain(|fid, (_, at)| pending.get(fid).is_some_and(|p| p.reasks > 0) && now.duration_since(*at) < OPEN_AT_MOST);
        let overdue = |fid: &str, p: &PendingFileStream| {
            let running = || streams.contains_key(&file_stream_id(fid, &p.sender, us));
            let kept = p.soon && (p.tapped || may_be_looked_at(p));
            if (p.lost && !running()) || (kept && gone(&p.sender)) {
                return Overdue::Now;
            }
            // Came before our session did, or with its replay, and nothing followed: once a
            // session, as an ask is later than both. An ask with no answer yet is the table's.
            let missed = || {
                self.session_at.is_some_and(|at| p.since <= at + window)
                    && !asking(fid)
                    && !bare(p)
                    && !self.may_still_come(p, window, now)
                    && !running()
            };
            let silent = if kept { !self.may_still_come(p, silent_for_an_ask(), now) } else { missed() };
            if silent { Overdue::Silent } else { Overdue::No }
        };
        let mut silent = HashMap::new();
        let mut late: Vec<(&String, &PendingFileStream)> = Vec::new();
        for (fid, p) in pending.iter().filter(|(fid, p)| !self.open.contains_key(*fid) && cut_stream_may_reask(p, false) && !super::blob_fill::fills(us, fid)) {
            let verdict = overdue(fid, p);
            if verdict == Overdue::Silent {
                let first = *silent.entry(fid.clone()).or_insert(self.silent.get(fid).copied().unwrap_or(now));
                if now.duration_since(first) >= silent_again_after() {
                    late.push((fid, p));
                }
            } else if verdict == Overdue::Now {
                late.push((fid, p));
            }
        }
        self.silent = silent;
        late.sort_unstable_by_key(|(fid, p)| (p.since, *fid));
        let mut asks = Vec::new();
        for (fid, p) in late {
            if self.open.len() >= OPEN_IN_ALL {
                break;
            }
            if self.open.values().filter(|(holder, _)| *holder == p.sender).count() < OPEN_PER_HOLDER {
                self.open.insert(fid.clone(), (p.sender.clone(), now));
                asks.push((fid.clone(), p.sender.clone()));
            }
        }
        asks
    }
}

#[cfg(test)]
#[path = "push_repair_tests.rs"]
mod tests;
