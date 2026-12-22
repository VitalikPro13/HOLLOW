//! The call throttle of our uploads to our storage node (S7, D16, Vitalik Q6): a call
//! NEVER pauses an upload, it slows it so the call keeps its share of the uplink. Inputs
//! are in-process only: this device's own call presence (`call_book`) and the stats the
//! call already samples (Dart, every two seconds). A bad sample can only slow our own
//! upload, never stop it ([`FLOOR_AVG`]).

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

/// The slowest an upload ever goes on average, whatever the call (128 kbit/s).
pub(crate) const FLOOR_AVG: f64 = 16.0 * 1024.0;
/// A body in flight never runs under this: the node closes a body averaging under
/// 64 KiB/s (blobd `MIN_BODY_RATE`), and S4 times bulk bodies at the same floor.
pub(crate) const BODY_MIN: f64 = 80.0 * 1024.0;
/// The bucket's burst.
pub(crate) const BURST: f64 = 64.0 * 1024.0;
/// Body pieces while throttled (1 MiB otherwise).
pub(crate) const THROTTLED_PIECE: u64 = 64 * 1024;
/// A stats sample counts this long.
const SAMPLE_FRESH: Duration = Duration::from_secs(10);
/// Uplink guess when nothing was measured and the call's estimate says nothing (2 Mbit/s).
const UNKNOWN_CAPACITY: f64 = 2_000_000.0 / 8.0;
const HEADROOM_MIN: f64 = 256_000.0 / 8.0;
const F_MIN: f64 = 1.0 / 16.0;
/// What a clean sample gives back of a line found slower than thought: a fifth in a minute
/// and a half, so a thin line is overrun a few times in a call, not every few seconds.
const REGAIN: f64 = 1.005;
/// Only bodies this long teach the throughput estimate.
pub(crate) const MEASURE_MIN_BYTES: u64 = 4 * 1024 * 1024;
const EWMA_ALPHA: f64 = 0.3;

/// One stats sample of this device's live calls (summed bitrate; worst loss and rtt;
/// lowest available bitrate). Rates in bits per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CallLoad {
    pub out_bps: u64,
    pub avail_out_bps: Option<u64>,
    pub loss_out: Option<f64>,
    pub rtt_ms: Option<u32>,
}

/// The throttle's state for one device.
#[derive(Debug)]
pub(crate) struct Throttle {
    in_call: bool,
    /// Capacity (bytes/s): what we measured before the call, frozen at its start.
    c_call: Option<f64>,
    /// The best the call's own estimate has shown; it stands in when nothing was measured.
    c_guess: Option<f64>,
    /// What the line carried when this call last ran into trouble: neither a speed measured
    /// on another network nor the guess outlives it.
    found: Option<f64>,
    /// Upload bytes handed out since the last sample, and since when.
    sent: (u64, Option<Instant>),
    start_avail: Option<u64>,
    start_rtt: Option<u32>,
    f: f64,
    troubled: bool,
    last: Option<(CallLoad, Instant)>,
    /// Our unthrottled upload throughput (bytes/s), EWMA.
    measured: Option<f64>,
}

impl Default for Throttle {
    fn default() -> Self {
        Throttle { in_call: false, c_call: None, c_guess: None, found: None, sent: (0, None), start_avail: None, start_rtt: None, f: 1.0, troubled: false, last: None, measured: None }
    }
}

impl Throttle {
    /// This device's call presence changed (the one source of "in a call").
    pub(crate) fn note_call(&mut self, active: bool) {
        if active && !self.in_call {
            self.c_call = self.measured;
            self.c_guess = None;
            self.found = None;
            self.sent = (0, None);
            self.troubled = false;
            self.start_avail = None;
            self.start_rtt = None;
            self.f = 1.0;
            self.last = None;
        }
        if !active {
            self.c_call = None;
            self.last = None;
        }
        self.in_call = active;
    }

    /// A stats sample; ignored outside a call.
    pub(crate) fn note_load(&mut self, load: CallLoad, now: Instant) {
        if !self.in_call {
            return;
        }
        let shown = estimate(load);
        self.c_guess = Some(self.c_guess.map_or(shown, |c| c.max(shown)));
        if self.start_avail.is_none() {
            self.start_avail = load.avail_out_bps;
        }
        if self.start_rtt.is_none() {
            self.start_rtt = load.rtt_ms;
        }
        let lossy = load.loss_out.is_some_and(|l| l > 0.02);
        let squeezed = matches!((load.avail_out_bps, self.start_avail), (Some(a), Some(s)) if (a as f64) < 0.75 * s as f64);
        let slow = matches!((load.rtt_ms, self.start_rtt), (Some(r), Some(s)) if f64::from(r) > 2.0 * f64::from(s) + 50.0);
        let up = self.take_sent(now);
        if lossy || squeezed || slow {
            // Only as the trouble begins: later samples show what we already slowed to.
            if !self.troubled && up > 0.0 {
                let carried = (up + load.out_bps as f64 / 8.0) * (1.0 - load.loss_out.unwrap_or(0.0).clamp(0.0, 1.0));
                self.found = Some(self.found.map_or(carried, |c| c.min(carried)));
            }
            self.f = (self.f / 2.0).max(F_MIN);
            self.troubled = true;
        } else {
            self.found = self.found.map(|c| c * REGAIN);
            self.f = (self.f * 1.25).min(1.0);
            self.troubled = false;
        }
        self.last = Some((load, now));
    }

    /// One unthrottled body's throughput up to the node's answer, for the next call's
    /// capacity.
    pub(crate) fn note_body(&mut self, bytes: u64, took: Duration) {
        if self.in_call || bytes < MEASURE_MIN_BYTES || took.is_zero() {
            return;
        }
        let rate = bytes as f64 / took.as_secs_f64();
        self.measured = Some(self.measured.map_or(rate, |m| m + EWMA_ALPHA * (rate - m)));
    }

    /// `bytes` of an upload go out now.
    pub(crate) fn note_sent(&mut self, bytes: u64, now: Instant) {
        if self.in_call {
            self.sent = (self.sent.0.saturating_add(bytes), self.sent.1.or(Some(now)));
        }
    }

    /// Our upload's bytes per second since the last sample.
    fn take_sent(&mut self, now: Instant) -> f64 {
        let (bytes, since) = std::mem::replace(&mut self.sent, (0, Some(now)));
        let took = since.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        if took.is_zero() { 0.0 } else { bytes as f64 / took.as_secs_f64() }
    }

    fn capacity(&self) -> f64 {
        let c = self.c_call.or(self.c_guess).unwrap_or(UNKNOWN_CAPACITY);
        self.found.map_or(c, |found| found.min(c))
    }

    /// The upload cap in bytes per second, `None` outside a call.
    pub(crate) fn cap(&self, now: Instant) -> Option<f64> {
        if !self.in_call {
            return None;
        }
        let fresh = self.last.filter(|(_, at)| now.saturating_duration_since(*at) <= SAMPLE_FRESH);
        let Some((load, _)) = fresh else {
            return Some((self.capacity() / 4.0).max(FLOOR_AVG));
        };
        let c = self.capacity();
        let headroom = (c / 5.0).max(HEADROOM_MIN);
        let room = c - load.out_bps as f64 / 8.0 - headroom;
        Some((room * self.f).max(FLOOR_AVG))
    }
}

/// The uplink a call's estimate shows. WebRTC raises it only a little past what the call
/// sends, so a voice call reads a few hundred kbit/s on any line: a low estimate the call
/// does not come near says nothing.
fn estimate(load: CallLoad) -> f64 {
    let Some(avail) = load.avail_out_bps else { return UNKNOWN_CAPACITY };
    let shown = avail as f64 / 8.0;
    if load.out_bps.saturating_mul(2) >= avail { shown } else { shown.max(UNKNOWN_CAPACITY) }
}

/// How fast a body in flight may go under `cap`, and how long to wait after a body of
/// `bytes` so the average comes to `cap` (the node's body floor forbids going slower).
pub(crate) fn body_plan(cap: Option<f64>, bytes: u64) -> (Option<f64>, Duration) {
    match cap {
        None => (None, Duration::ZERO),
        Some(c) if c >= BODY_MIN => (Some(c), Duration::ZERO),
        Some(c) => {
            let gap = bytes as f64 / c.max(1.0) - bytes as f64 / BODY_MIN;
            (Some(BODY_MIN), Duration::from_secs_f64(gap.max(0.0)))
        }
    }
}

/// A token bucket: `take` refills by elapsed time under a short lock, deducts, and sleeps
/// once for any deficit outside the lock (no polling).
#[derive(Debug)]
pub(crate) struct Bucket {
    inner: Mutex<(f64, Instant)>,
}

impl Default for Bucket {
    fn default() -> Self {
        Bucket { inner: Mutex::new((BURST, Instant::now())) }
    }
}

impl Bucket {
    /// How long to wait before `n` bytes may go at `rate` bytes/s (`None`: no limit).
    pub(crate) fn charge(&self, n: u64, rate: Option<f64>, now: Instant) -> Duration {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(rate) = rate.filter(|r| *r > 0.0) else {
            *g = (BURST, now);
            return Duration::ZERO;
        };
        let (tokens, at) = *g;
        let refilled = (tokens + now.saturating_duration_since(at).as_secs_f64() * rate).min(BURST);
        let left = refilled - n as f64;
        *g = (left, now);
        if left >= 0.0 { Duration::ZERO } else { Duration::from_secs_f64(-left / rate) }
    }
}

#[cfg(test)]
#[path = "blob_pace_tests.rs"]
mod tests;
