//! Simulcast layer selection + RTP rewrite for ONE egress leg.
//!
//! The ingest leg may carry two rid-keyed layers and each egress leg forwards exactly
//! one, chosen at attach time by packet selection with no re-encode. The layers are
//! independent RTP sources, so a leg that SWITCHES rewrites seq/ts offsets and VP8
//! PictureID / TL0PICIDX / KEYIDX continuity into one stream; the payload stays SFrame
//! ciphertext because the descriptor rides in the clear before the encrypted frame.
//!
//! Iron rules:
//! - A NON-simulcast source (every old sharer) is passthrough, byte-identical.
//! - Switches happen ONLY on the target layer's keyframe start (VP8 S-bit,
//!   partition 0, P-bit 0); anything else decodes garbage. Non-VP8 layered streams
//!   lock to their first layer, since the descriptor rewrite is VP8-only.
//! - The OLD layer keeps flowing while a switch waits for its keyframe.
//! - Each leg's output sequence starts in rollover 0 and never jumps (#202): the
//!   viewer's SRTP context starts at ROC 0 (RFC 3711 3.3.1, nothing signals another)
//!   while str0m protects with the high bits of the extended seq it is handed, so a
//!   leg attached after the ingest wrapped, or fed by a replaced ingest, would fail
//!   SRTP authentication at the viewer on every packet, forever.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use str0m::media::Rid;
use str0m::rtp::{Vp8Descriptor, Vp8Patch};

/// Contract rid names (must match `ScreenShareService`'s simulcast encodings).
pub(crate) const RID_FULL: &str = "f";
pub(crate) const RID_LOW: &str = "q";

/// Nominal 90 kHz timestamp step across a layer switch; only playout pacing at the
/// switch instant depends on it.
const TS_STEP: u32 = 3000;

/// The longest gap a switch carries into ts (10 s at 90 kHz).
const MAX_SWITCH_GAP: u32 = 900_000;

/// An output step at least this far either way is a new source, never loss or
/// reordering: past it a receiver's SRTP index guess picks the wrong rollover.
const SEQ_HORIZON: u64 = 0x8000;

/// What to do with one fanned-out packet.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Forward with these (possibly rewritten) values.
    Forward {
        seq: u64,
        ts: u32,
        /// VP8 descriptor rewrite to apply at serialization; `None` = already continuous.
        patch: Option<Vp8Patch>,
    },
    Drop,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Nothing forwarded yet.
    Idle,
    /// Non-rid single stream: byte-identical passthrough.
    Passthrough,
    /// Rid-keyed source; exactly one layer forwarded at a time.
    Layered { current: Rid },
}

/// Per-egress-leg selection and rewrite state. Pure: the pump owns the timers.
pub(crate) struct LayerSelect {
    desired: Option<Rid>,
    mode: Mode,
    /// Rewrite offsets. `seq_off` drops the input's rollovers at the first packet
    /// (the low 16 bits pass unchanged), `ts_off` is identity until the first switch.
    seq_off: i64,
    ts_off: u32,
    pid_off: u16, // 15-bit PictureID space
    tl0_off: u8,
    key_off: u8, // 5-bit KEYIDX space
    /// Last forwarded OUTPUT values (post-rewrite) — switch continuity.
    last_out_seq: Option<u64>,
    last_out_ts: u32,
    last_out_pid: Option<u16>,
    last_out_tl0: Option<u8>,
    last_out_key: Option<u8>,
    /// SSRC of the last forwarded packet: a new one is a new source to stitch on.
    last_src: Option<u32>,
    /// (SSRC, input seq) where the current source began on this leg.
    floor: Option<(u32, u64)>,
    /// The mode has ever switched — from then on VP8 descriptors are patched.
    switched: bool,
    /// Arrival clock of the packet being decided (`on_packet_at`), and of the last
    /// forwarded one: a switch advances ts by the time that passed, never less than
    /// one frame, so the viewer schedules the new layer at the right moment.
    now: Option<Instant>,
    last_out_at: Option<Instant>,
    /// The forwarded stream's frame interval in ts ticks (one frame at its rate).
    frame_step: Option<u32>,
}

impl LayerSelect {
    pub(crate) fn new(desired: Option<Rid>) -> Self {
        Self {
            desired,
            mode: Mode::Idle,
            seq_off: 0,
            ts_off: 0,
            pid_off: 0,
            tl0_off: 0,
            key_off: 0,
            last_out_seq: None,
            last_out_ts: 0,
            last_out_pid: None,
            last_out_tl0: None,
            last_out_key: None,
            last_src: None,
            floor: None,
            switched: false,
            now: None,
            last_out_at: None,
            frame_step: None,
        }
    }

    /// `on_packet` with the packet's arrival time, which sizes a switch's ts step.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_packet_at(
        &mut self,
        now: Instant,
        rid: Option<Rid>,
        src: u32,
        seq: u64,
        ts: u32,
        payload: &[u8],
        is_vp8: bool,
    ) -> Verdict {
        self.now = Some(now);
        self.on_packet(rid, src, seq, ts, payload, is_vp8)
    }

    /// The ts step across a switch: the time since the last forwarded packet, at
    /// least one frame. Without a clock, the nominal 30 fps step.
    fn switch_step(&self) -> u32 {
        let (Some(now), Some(last)) = (self.now, self.last_out_at) else {
            return TS_STEP;
        };
        let ticks = now.saturating_duration_since(last).as_micros().saturating_mul(9) / 100;
        let frame = self.frame_step.unwrap_or(TS_STEP);
        (ticks.min(MAX_SWITCH_GAP as u128) as u32).max(frame)
    }

    /// The layer this leg is trying to forward (pump-owned policy).
    pub(crate) fn desired(&self) -> Option<Rid> {
        self.desired
    }

    pub(crate) fn set_desired(&mut self, desired: Option<Rid>) {
        self.desired = desired;
    }

    /// The layer currently being forwarded, when rid-keyed.
    pub(crate) fn current(&self) -> Option<Rid> {
        match self.mode {
            Mode::Layered { current } => Some(current),
            _ => None,
        }
    }

    /// True while a switch is pending, so the pump keeps requesting keyframes.
    pub(crate) fn switch_pending(&self) -> bool {
        match self.mode {
            Mode::Layered { current } => {
                self.desired.is_some_and(|d| d != current)
            }
            _ => false,
        }
    }

    /// Decide one packet. `src`/`seq`/`ts` are the INPUT stream values (SSRC,
    /// extended seq, timestamp); on `Forward` the caller writes the returned values.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_packet(
        &mut self,
        rid: Option<Rid>,
        src: u32,
        seq: u64,
        ts: u32,
        payload: &[u8],
        is_vp8: bool,
    ) -> Verdict {
        match (self.mode, rid) {
            (Mode::Idle, None) => {
                self.mode = Mode::Passthrough;
                self.forward(src, seq, ts, payload, is_vp8)
            }
            (Mode::Passthrough, None) => self.forward(src, seq, ts, payload, is_vp8),
            // Source turned out layered after all (late rid resolution): adopt the first
            // rid'd packet's layer, and the switch machinery corrects it afterwards.
            (Mode::Idle | Mode::Passthrough, Some(r)) => {
                if let Some(d) = self.desired {
                    if d != r && self.mode == Mode::Idle {
                        // Wait for the layer we want; the pump's dry-layer fallback
                        // re-desires if it never flows.
                        return Verdict::Drop;
                    }
                }
                self.mode = Mode::Layered { current: r };
                self.forward(src, seq, ts, payload, is_vp8)
            }
            // Rid-keyed source produced an unmapped packet — defensive drop.
            (Mode::Layered { .. }, None) => Verdict::Drop,
            (Mode::Layered { current }, Some(r)) => {
                if r == current {
                    return self.forward(src, seq, ts, payload, is_vp8);
                }
                let Some(desired) = self.desired else {
                    return Verdict::Drop;
                };
                if r != desired {
                    return Verdict::Drop;
                }
                // Switch target: only on its keyframe start, VP8 only.
                if !is_vp8 {
                    return Verdict::Drop;
                }
                let Ok(desc) = Vp8Descriptor::parse(payload) else {
                    return Verdict::Drop;
                };
                if !desc.starts_keyframe(payload) {
                    return Verdict::Drop;
                }
                // Compute continuity offsets from the last forwarded output.
                if let Some(last) = self.last_out_seq {
                    self.seq_off = (last as i64).wrapping_add(1).wrapping_sub(seq as i64);
                    self.ts_off = self.last_out_ts.wrapping_add(self.switch_step()).wrapping_sub(ts);
                } else {
                    self.seq_off = 0;
                    self.ts_off = 0;
                }
                if let (Some(pid), Some(last)) = (desc.picture_id(), self.last_out_pid) {
                    self.pid_off = last.wrapping_add(1).wrapping_sub(pid) & 0x7FFF;
                }
                if let (Some(tl0), Some(last)) = (desc.tl0_pic_idx(), self.last_out_tl0) {
                    self.tl0_off = last.wrapping_add(1).wrapping_sub(tl0);
                }
                if let (Some(key), Some(last)) = (desc.key_idx(), self.last_out_key) {
                    self.key_off = last.wrapping_add(1).wrapping_sub(key) & 0x1F;
                }
                self.switched = true;
                self.mode = Mode::Layered { current: r };
                self.forward(src, seq, ts, payload, is_vp8)
            }
        }
    }

    fn forward(&mut self, src: u32, seq: u64, ts: u32, payload: &[u8], is_vp8: bool) -> Verdict {
        if self
            .floor
            .is_some_and(|(fs, fseq)| fs == src && seq < fseq && fseq - seq < SEQ_HORIZON)
        {
            // Sent shortly before its source began on this leg (a layer's late
            // pre-keyframe packet): any number it got would repeat one already used.
            // Far below is a restarted numbering, stitched on below.
            return Verdict::Drop;
        }
        match self.last_out_seq {
            None => {
                self.seq_off = (((seq >> 16) << 16) as i64).wrapping_neg();
                self.floor = Some((src, seq));
            }
            Some(last) => {
                let step = (seq as i64).wrapping_add(self.seq_off).wrapping_sub(last as i64);
                if self.last_src != Some(src) || step.unsigned_abs() >= SEQ_HORIZON {
                    // A replaced ingest (or a new SSRC) restarts the input numbering;
                    // the viewer must see one continuous sequence.
                    self.seq_off = (last as i64).wrapping_add(1).wrapping_sub(seq as i64);
                    self.floor = Some((src, seq));
                }
            }
        }
        // Wrapping: peer-chosen extended seqs must never panic a debug build.
        let out = (seq as i64).wrapping_add(self.seq_off);
        if out < 0 {
            // Late packet from before this leg's first one: no ROC-0 index exists.
            return Verdict::Drop;
        }
        let out_seq = out as u64;
        self.last_src = Some(src);
        let out_ts = ts.wrapping_add(self.ts_off);
        if let Some(now) = self.now {
            let step = out_ts.wrapping_sub(self.last_out_ts);
            if self.last_out_at.is_some() && step > 0 && step < 90_000 {
                self.frame_step = Some(step);
            }
            self.last_out_at = Some(now);
        }
        // The highest, so a late packet never makes a later stitch reuse a number.
        self.last_out_seq = Some(self.last_out_seq.map_or(out_seq, |l| l.max(out_seq)));
        self.last_out_ts = out_ts;
        let mut patch = None;
        if is_vp8 && matches!(self.mode, Mode::Layered { .. }) {
            // Track descriptor continuity (and patch it once offsets exist).
            if let Ok(desc) = Vp8Descriptor::parse(payload) {
                if let Some(pid) = desc.picture_id() {
                    self.last_out_pid = Some(pid.wrapping_add(self.pid_off) & 0x7FFF);
                }
                if let Some(tl0) = desc.tl0_pic_idx() {
                    self.last_out_tl0 = Some(tl0.wrapping_add(self.tl0_off));
                }
                if let Some(key) = desc.key_idx() {
                    self.last_out_key = Some(key.wrapping_add(self.key_off) & 0x1F);
                }
                if self.switched {
                    let mut b = desc.patch();
                    if let Some(pid) = self.last_out_pid {
                        b = b.picture_id(pid);
                    }
                    if let Some(tl0) = self.last_out_tl0 {
                        b = b.tl0_pic_idx(tl0);
                    }
                    if let Some(key) = self.last_out_key {
                        b = b.key_idx(key);
                    }
                    // A build failure (field absent, or a value that will not fit) forwards
                    // unpatched, which only matters across a switch on descriptors carrying
                    // those fields, where the build succeeds.
                    patch = b.build().ok();
                }
            }
        }
        Verdict::Forward { seq: out_seq, ts: out_ts, patch }
    }
}

/// When an egress leg's layer has gone dry and the leg should ride another.
///
/// libwebrtc pauses a simulcast layer outright when its estimate dips while the
/// lower layer keeps encoding the SAME captured frames, so frames of another layer
/// arriving while ours do not are the pause itself, seen within a few frames. The
/// absolute rule stays for sources whose layers do not move together.
#[derive(Debug, Default)]
pub(crate) struct PauseWatch {
    last_forwarded: Option<Instant>,
    first_seen: Option<Instant>,
    /// Frames of other layers since the last forwarded packet (or the first seen).
    other_frames: u32,
}

impl PauseWatch {
    /// Quiet this long while other layers flow = paused.
    pub(crate) const PAUSED_AFTER: Duration = Duration::from_millis(300);
    /// Frames another layer must deliver meanwhile: a slow share, or a frame or two
    /// the encoder dropped on one layer, never reads as a pause.
    pub(crate) const OTHER_FRAMES: u32 = 8;
    /// Nothing forwarded yet: the wanted layer may start a moment after the others.
    pub(crate) const START_AFTER: Duration = Duration::from_secs(1);
    /// Dry after this long, even when another layer delivered only a few frames.
    pub(crate) const DRY_AFTER: Duration = Duration::from_millis(2500);
    /// Frames another layer must deliver for the long rule: a phone sends nothing on
    /// ANY layer while its screen is still, and the first frame after belongs to
    /// whichever encoder finishes first, so our layer being quiet then is no pause.
    pub(crate) const DRY_OTHER_FRAMES: u32 = 3;

    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn on_seen(&mut self, now: Instant) {
        self.first_seen.get_or_insert(now);
    }

    pub(crate) fn on_forwarded(&mut self, now: Instant) {
        self.last_forwarded = Some(now);
        self.other_frames = 0;
    }

    /// A frame ended on a layer this leg neither forwards nor waits for.
    pub(crate) fn on_other_frame(&mut self) {
        self.other_frames = self.other_frames.saturating_add(1);
    }

    /// The leg chose another layer: its quiet time starts over.
    pub(crate) fn on_switch(&mut self, now: Instant) {
        self.on_forwarded(now);
    }

    pub(crate) fn starving(&self, now: Instant) -> bool {
        let (since, paused_after) = match (self.last_forwarded, self.first_seen) {
            (Some(t), _) => (t, Self::PAUSED_AFTER),
            (None, Some(t)) => (t, Self::START_AFTER),
            (None, None) => return false,
        };
        let quiet = now.saturating_duration_since(since);
        (quiet > Self::DRY_AFTER && self.other_frames >= Self::DRY_OTHER_FRAMES)
            || (quiet >= paused_after && self.other_frames >= Self::OTHER_FRAMES)
    }
}

/// One egress leg's layer policy: when to leave a dry layer, when to climb back to
/// the ideal one, and which layer a keyframe ask names. Pure (the caller passes the
/// clock), so its timing is testable; the pump feeds it every fanned packet.
pub(crate) struct LayerPolicy {
    ideal: Rid,
    last_seen: HashMap<Rid, Instant>,
    /// Since when the ideal layer has flowed without a gap over a second.
    ideal_since: Option<Instant>,
    gate: UpgradeGate,
    watch: PauseWatch,
    last_check: Instant,
    last_switch_kf: Option<Instant>,
    /// A fallback still waiting for its new layer's keyframe.
    leaving: Option<Leaving>,
}

struct Leaving {
    /// The layer the fallback left.
    from: Rid,
    /// The climb-back gate as it stood before the fallback.
    gate: UpgradeGate,
    /// Frames of `from` forwarded since.
    frames: u32,
}

impl LayerPolicy {
    /// How often the policy runs (on a packet's arrival): a pause is seen within
    /// `PauseWatch::PAUSED_AFTER` plus this.
    pub(crate) const EVERY: Duration = Duration::from_millis(100);
    /// The ideal layer must have delivered within this to climb back to it: a pause
    /// is judged in about this time, so an older frame may belong to a paused layer.
    pub(crate) const IDEAL_FRESH: Duration = Duration::from_millis(300);
    /// Frames of the left layer that cancel a fallback still waiting for its
    /// keyframe: two, so one late packet from before the gap never does.
    pub(crate) const RESUMED_FRAMES: u32 = 2;

    pub(crate) fn new(ideal: Rid, now: Instant) -> Self {
        Self {
            ideal,
            last_seen: HashMap::new(),
            ideal_since: None,
            gate: UpgradeGate::new(),
            watch: PauseWatch::new(),
            last_check: now,
            last_switch_kf: None,
            leaving: None,
        }
    }

    /// A fanned packet arrived, forwarded or not. Runs the policy at most every
    /// `EVERY`; `ask` takes each keyframe request (None = every layer).
    pub(crate) fn on_packet(
        &mut self,
        now: Instant,
        rid: Option<Rid>,
        select: &mut LayerSelect,
        mut ask: impl FnMut(Option<Rid>),
    ) {
        self.watch.on_seen(now);
        if let Some(r) = rid {
            if r == self.ideal {
                let gap = self
                    .last_seen
                    .get(&r)
                    .is_none_or(|t| now.saturating_duration_since(*t) > Duration::from_secs(1));
                if gap || self.ideal_since.is_none() {
                    self.ideal_since = Some(now);
                }
            }
            self.last_seen.insert(r, now);
        }
        if now.saturating_duration_since(self.last_check) < Self::EVERY {
            return;
        }
        self.last_check = now;
        let desired = select.desired();
        if self.watch.starving(now) {
            // Ride whatever flows: libwebrtc pauses layers under pressure and a
            // foreign sharer may ignore the f/q rids.
            let flowing = self.last_seen.iter().find(|(r, t)| {
                Some(**r) != desired && now.saturating_duration_since(**t) < Duration::from_secs(1)
            });
            if let Some((r, _)) = flowing {
                let r = *r;
                hollow_log!(
                    "[HOLLOW-FWD] egress layer '{}' dry — falling back to '{r}'",
                    desired.map(|d| d.to_string()).unwrap_or_default()
                );
                let before = self.gate.clone();
                if desired == Some(self.ideal) {
                    // If the climb-back we just made failed to stick, the next waits longer.
                    self.gate.on_fallback(now);
                    // The layer that just paused was "flowing for 5 s" a moment ago.
                    self.ideal_since = None;
                }
                self.leaving = select.current().filter(|c| Some(*c) == desired).map(|from| Leaving {
                    from,
                    gate: before,
                    frames: 0,
                });
                select.set_desired(Some(r));
                self.watch.on_switch(now);
                ask(Some(r));
            }
        } else if desired != Some(self.ideal)
            && self
                .last_seen
                .get(&self.ideal)
                .is_some_and(|t| now.saturating_duration_since(*t) < Self::IDEAL_FRESH)
            && self
                .ideal_since
                .is_some_and(|t| now.saturating_duration_since(t) > self.gate.required())
        {
            hollow_log!(
                "[HOLLOW-FWD] egress returning to layer '{}' (after {:?} stable)",
                self.ideal,
                self.gate.required()
            );
            self.gate.on_upgrade(now);
            self.leaving = None;
            select.set_desired(Some(self.ideal));
            ask(Some(self.ideal));
        }
        if select.switch_pending()
            && self
                .last_switch_kf
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
        {
            self.last_switch_kf = Some(now);
            ask(select.desired());
        }
    }

    /// What the selector did with a packet: `forwarded`, or dropped. `frame_end` is
    /// its RTP marker.
    pub(crate) fn on_verdict(
        &mut self,
        now: Instant,
        rid: Option<Rid>,
        frame_end: bool,
        forwarded: bool,
        select: &mut LayerSelect,
    ) {
        if !forwarded {
            if frame_end && rid.is_some() && rid != select.desired() {
                self.watch.on_other_frame();
            }
            return;
        }
        self.watch.on_forwarded(now);
        let Some(l) = self.leaving.as_mut() else { return };
        if !select.switch_pending() {
            // The new layer's keyframe landed: the fallback happened.
            self.leaving = None;
        } else if frame_end && rid == Some(l.from) {
            l.frames += 1;
            if l.frames >= Self::RESUMED_FRAMES {
                // The layer we left came back before the new one's keyframe: stay,
                // as if the hiccup never happened.
                hollow_log!("[HOLLOW-FWD] egress layer '{}' resumed — staying on it", l.from);
                select.set_desired(Some(l.from));
                self.gate = l.gate.clone();
                self.leaving = None;
            }
        }
    }

    /// The layer a viewer's keyframe ask goes to. Mid-switch every layer: the one we
    /// leave may be paused, and the one we wait for may be paused again.
    pub(crate) fn keyframe_target(select: &LayerSelect) -> Option<Rid> {
        if select.switch_pending() {
            None
        } else {
            select.current().or(select.desired())
        }
    }
}

/// Adaptive hysteresis for returning to the ideal (high) layer.
///
/// A FIXED climb-back delay is an oscillator on any link that cannot sustain the
/// high layer: it flows briefly while libwebrtc probes upward, we upgrade, the
/// allocator starves it again, forever, and a viewer flapping between resolutions
/// every few seconds is worse to watch than simply staying low. So each upgrade
/// that fails to STICK makes the next one wait longer, while a recovered link
/// still climbs back promptly and resets the penalty. Pure, so it is testable.
#[derive(Debug, Clone)]
pub(crate) struct UpgradeGate {
    required: Duration,
    /// When we last climbed back to the ideal layer.
    last_upgrade: Option<Instant>,
}

impl UpgradeGate {
    /// First climb-back is quick — a one-off dip should not cost quality.
    pub(crate) const BASE: Duration = Duration::from_secs(5);
    /// Never make a recovered link wait longer than this to get quality back.
    pub(crate) const MAX: Duration = Duration::from_secs(60);
    /// An upgrade that dies within this window did not "stick".
    pub(crate) const STUCK_AFTER: Duration = Duration::from_secs(30);

    pub(crate) fn new() -> Self {
        Self { required: Self::BASE, last_upgrade: None }
    }

    /// How long the ideal layer must flow before we climb back.
    pub(crate) fn required(&self) -> Duration {
        self.required
    }

    pub(crate) fn on_upgrade(&mut self, now: Instant) {
        self.last_upgrade = Some(now);
    }

    /// We fell off the ideal layer. If that upgrade had only just happened,
    /// the link cannot hold it — back off before trying again.
    pub(crate) fn on_fallback(&mut self, now: Instant) {
        let stuck = self
            .last_upgrade
            .is_none_or(|t| now.duration_since(t) >= Self::STUCK_AFTER);
        if stuck {
            // It held for a good while, so this is a fresh dip, not a flap.
            self.required = Self::BASE;
        } else {
            self.required = (self.required * 3).min(Self::MAX);
        }
        self.last_upgrade = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rid(s: &str) -> Rid {
        Rid::from(s)
    }

    /// VP8 payload: X|S set, I (15-bit pid) + L (tl0) + T + K (keyidx) present (str0m's
    /// parser requires T whenever L is set), then the payload header byte.
    fn vp8_key(pid: u16, tl0: u8, key: u8) -> Vec<u8> {
        vec![
            0x90,                          // X | S, partition 0
            0xF0,                          // I | L | T | K
            0x80 | ((pid >> 8) as u8),     // pid hi (M bit = 15-bit)
            (pid & 0xFF) as u8,            // pid lo
            tl0,
            key & 0x1F, // TID 0 | Y 0 | KEYIDX
            0x00, // payload header: P=0 → keyframe
            0xAA, 0xBB,
        ]
    }

    fn vp8_delta(pid: u16, tl0: u8, key: u8) -> Vec<u8> {
        let mut p = vp8_key(pid, tl0, key);
        p[6] = 0x01; // P=1 → interframe
        p
    }

    /// Continuation packet of a frame (S bit clear) — never a switch point.
    fn vp8_cont(pid: u16, tl0: u8, key: u8) -> Vec<u8> {
        let mut p = vp8_key(pid, tl0, key);
        p[0] = 0x80; // X only, S clear
        p
    }

    fn fwd(v: Verdict) -> (u64, u32, Option<Vp8Patch>) {
        match v {
            Verdict::Forward { seq, ts, patch } => (seq, ts, patch),
            Verdict::Drop => panic!("expected Forward, got Drop"),
        }
    }

    #[test]
    fn non_rid_source_is_pure_passthrough() {
        let mut s = LayerSelect::new(Some(rid(RID_LOW)));
        // Even with a desired layer set, a rid-less source passes through untouched.
        let (seq, ts, patch) = fwd(s.on_packet(None, 7, 1000, 90_000, &vp8_key(5, 1, 0), true));
        assert_eq!((seq, ts), (1000, 90_000));
        assert!(patch.is_none());
        let (seq, ts, patch) = fwd(s.on_packet(None, 7, 1001, 93_000, &vp8_delta(6, 1, 0), true));
        assert_eq!((seq, ts), (1001, 93_000));
        assert!(patch.is_none());
    }

    #[test]
    fn waits_for_desired_layer_then_forwards_identity() {
        let mut s = LayerSelect::new(Some(rid(RID_LOW)));
        assert_eq!(
            s.on_packet(Some(rid(RID_FULL)), 1, 10, 1000, &vp8_key(1, 1, 0), true),
            Verdict::Drop
        );
        let (seq, ts, patch) = fwd(s.on_packet(Some(rid(RID_LOW)), 2, 500, 7000, &vp8_key(9, 2, 1), true));
        assert_eq!((seq, ts), (500, 7000));
        assert!(patch.is_none());
        assert_eq!(s.current(), Some(rid(RID_LOW)));
        assert_eq!(
            s.on_packet(Some(rid(RID_FULL)), 1, 11, 1030, &vp8_delta(2, 1, 0), true),
            Verdict::Drop
        );
    }

    #[test]
    fn switch_waits_for_keyframe_and_rewrites_continuously() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 100, 3000, &vp8_key(50, 4, 2), true));
        let (seq, ts, _) = fwd(s.on_packet(Some(rid(RID_FULL)), 1, 101, 6000, &vp8_delta(51, 4, 2), true));
        assert_eq!((seq, ts), (101, 6000));
        s.set_desired(Some(rid(RID_LOW)));
        assert!(s.switch_pending());
        // Low-layer DELTA frames must not switch (would decode garbage)...
        assert_eq!(
            s.on_packet(Some(rid(RID_LOW)), 2, 900, 500_000, &vp8_delta(7, 1, 0), true),
            Verdict::Drop
        );
        // ...and the old layer keeps flowing meanwhile (make-before-break).
        let (seq, _, _) = fwd(s.on_packet(Some(rid(RID_FULL)), 1, 102, 9000, &vp8_delta(52, 4, 2), true));
        assert_eq!(seq, 102);
        // The low layer's keyframe start lands: switch with continuity.
        let (seq, ts, patch) =
            fwd(s.on_packet(Some(rid(RID_LOW)), 2, 901, 512_000, &vp8_key(8, 2, 1), true));
        assert_eq!(seq, 103, "seq continues from the last forwarded packet");
        assert_eq!(ts, 9000 + 3000, "ts advances one nominal frame step");
        assert!(patch.is_some(), "descriptor continuity patch after a switch");
        assert!(!s.switch_pending());
        assert_eq!(s.current(), Some(rid(RID_LOW)));
        let (seq, ts, patch) =
            fwd(s.on_packet(Some(rid(RID_LOW)), 2, 902, 515_000, &vp8_delta(9, 2, 1), true));
        assert_eq!(seq, 104);
        assert_eq!(ts, 12_000 + 3000);
        assert!(patch.is_some());
        assert_eq!(
            s.on_packet(Some(rid(RID_FULL)), 1, 103, 12_000, &vp8_delta(53, 4, 2), true),
            Verdict::Drop
        );
    }

    #[test]
    fn switch_ignores_continuation_packets() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 1, 0, &vp8_key(1, 1, 0), true));
        s.set_desired(Some(rid(RID_LOW)));
        // A continuation packet (S clear) of a keyframe cannot be the switch point.
        assert_eq!(
            s.on_packet(Some(rid(RID_LOW)), 2, 40, 999, &vp8_cont(2, 1, 0), true),
            Verdict::Drop
        );
    }

    #[test]
    fn non_vp8_layered_locks_and_never_switches() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        let payload = [0x12, 0x34, 0x56];
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 1, 0, &payload, false));
        s.set_desired(Some(rid(RID_LOW)));
        // Non-VP8: no keyframe detection and no descriptor patch, so the leg stays
        // on its locked layer.
        assert_eq!(s.on_packet(Some(rid(RID_LOW)), 2, 2, 30, &payload, false), Verdict::Drop);
        let (seq, _, patch) = fwd(s.on_packet(Some(rid(RID_FULL)), 1, 2, 30, &payload, false));
        assert_eq!(seq, 2);
        assert!(patch.is_none());
    }

    #[test]
    fn picture_id_wraps_across_switch() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 10, 0, &vp8_key(0x7FFE, 250, 30), true));
        s.set_desired(Some(rid(RID_LOW)));
        let (_, _, patch) = fwd(s.on_packet(Some(rid(RID_LOW)), 2, 90, 100, &vp8_key(3, 9, 4), true));
        assert!(patch.is_some());
        assert_eq!(s.last_out_pid, Some(0x7FFF));
        // Next low frame gets 0x0000 (wrapped).
        fwd(s.on_packet(Some(rid(RID_LOW)), 2, 91, 200, &vp8_delta(4, 9, 4), true));
        assert_eq!(s.last_out_pid, Some(0x0000));
    }

    #[test]
    fn upgrade_gate_backs_off_only_on_flapping() {
        let t0 = Instant::now();
        let mut g = UpgradeGate::new();
        assert_eq!(g.required(), UpgradeGate::BASE);

        // An upgrade that dies almost immediately means the link cannot hold it.
        g.on_upgrade(t0);
        g.on_fallback(t0 + Duration::from_secs(3));
        assert_eq!(g.required(), UpgradeGate::BASE * 3);

        g.on_upgrade(t0 + Duration::from_secs(10));
        g.on_fallback(t0 + Duration::from_secs(13));
        assert_eq!(g.required(), UpgradeGate::BASE * 9);

        // Capped.
        for i in 0..10 {
            let t = t0 + Duration::from_secs(100 + i * 10);
            g.on_upgrade(t);
            g.on_fallback(t + Duration::from_secs(2));
        }
        assert_eq!(g.required(), UpgradeGate::MAX);

        // An upgrade that HELD is a fresh dip, not a flap, so the next climb-back
        // must be prompt again.
        let t = t0 + Duration::from_secs(1000);
        g.on_upgrade(t);
        g.on_fallback(t + UpgradeGate::STUCK_AFTER + Duration::from_secs(1));
        assert_eq!(g.required(), UpgradeGate::BASE);
    }

    #[test]
    fn upgrade_gate_first_fallback_without_upgrade_is_not_a_flap() {
        // Falling off the ideal layer before ever climbing to it must not penalise
        // the first climb-back.
        let mut g = UpgradeGate::new();
        g.on_fallback(Instant::now());
        assert_eq!(g.required(), UpgradeGate::BASE);
    }

    #[test]
    fn late_rid_resolution_adopts_first_layer() {
        let mut s = LayerSelect::new(None);
        fwd(s.on_packet(None, 7, 5, 0, &vp8_key(1, 1, 0), true));
        // ...then rids resolve: adopt the first tagged layer, keep identity.
        let (seq, _, _) = fwd(s.on_packet(Some(rid(RID_FULL)), 1, 6, 3000, &vp8_delta(2, 1, 0), true));
        assert_eq!(seq, 6);
        assert_eq!(s.current(), Some(rid(RID_FULL)));
    }

    /// #202: a viewer attaching after the share's 16-bit seq wrapped got the
    /// ingest's rollover count, which its SRTP context (ROC 0) cannot authenticate.
    #[test]
    fn a_leg_attached_after_the_ingest_wrapped_starts_in_rollover_zero() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        let at = |roc: u64, low: u64| (roc << 16) | low;
        let (seq, ts, _) = fwd(s.on_packet(None, 7, at(20, 30_721), 1000, &[0xAA], false));
        assert_eq!((seq, ts), (30_721, 1000), "low 16 bits and ts pass, rollovers do not");
        assert_eq!(fwd(s.on_packet(None, 7, at(20, 30_722), 1000, &[0xAA], false)).0, 30_722);
        assert_eq!(fwd(s.on_packet(None, 7, at(20, 50_000), 1000, &[0xAA], false)).0, 50_000);
        assert_eq!(fwd(s.on_packet(None, 7, at(20, 65_535), 1000, &[0xAA], false)).0, 65_535);
        assert_eq!(
            fwd(s.on_packet(None, 7, at(21, 0), 1000, &[0xAA], false)).0,
            65_536,
            "a wrap during the leg's life is an ordinary rollover at the viewer"
        );
        // A layered source attaching late starts in rollover 0 too.
        let mut l = LayerSelect::new(Some(rid(RID_FULL)));
        let (seq, _, _) =
            fwd(l.on_packet(Some(rid(RID_FULL)), 1, at(9, 4), 0, &vp8_key(1, 1, 0), true));
        assert_eq!(seq, 4);
    }

    /// A replaced ingest leg restarts str0m's extended seq (and a new sharer PC its
    /// SSRC): the viewer must keep seeing one continuous sequence, or its SRTP
    /// index guess lands in the wrong rollover and every packet fails.
    #[test]
    fn a_replaced_ingest_continues_the_legs_sequence() {
        let mut s = LayerSelect::new(None);
        for i in 0..3u64 {
            fwd(s.on_packet(None, 7, (3 << 16) | (100 + i), 0, &[0], false));
        }
        // Same SSRC, the new ingest register starts back at rollover 0.
        assert_eq!(fwd(s.on_packet(None, 7, 103, 0, &[0], false)).0, 103);
        let (seq, _, _) = fwd(s.on_packet(None, 7, 40_000, 0, &[0], false));
        assert_eq!(seq, 104, "a jump past the SRTP guess horizon is stitched on");
        assert_eq!(fwd(s.on_packet(None, 7, 40_001, 0, &[0], false)).0, 105);
        // A new SSRC is a new source even when its numbers look close.
        assert_eq!(fwd(s.on_packet(None, 8, 40_010, 0, &[0], false)).0, 106);
        assert_eq!(fwd(s.on_packet(None, 8, 40_011, 0, &[0], false)).0, 107);
        // Loss within the horizon stays a gap the viewer can see and NACK.
        assert_eq!(fwd(s.on_packet(None, 8, 40_111, 0, &[0], false)).0, 207);
    }

    /// Reordering stays reordering: a late packet keeps its place and never moves
    /// the point a later stitch continues from; one older than the leg's first
    /// packet has no rollover-0 number and drops.
    #[test]
    fn late_packets_keep_their_place_and_never_rewind_the_leg() {
        let mut s = LayerSelect::new(None);
        assert_eq!(fwd(s.on_packet(None, 7, (5 << 16) | 3, 0, &[0], false)).0, 3);
        assert_eq!(s.on_packet(None, 7, (5 << 16) - 2, 0, &[0], false), Verdict::Drop);
        assert_eq!(fwd(s.on_packet(None, 7, (5 << 16) | 10, 0, &[0], false)).0, 10);
        assert_eq!(fwd(s.on_packet(None, 7, (5 << 16) | 8, 0, &[0], false)).0, 8);
        assert_eq!(fwd(s.on_packet(None, 9, 50, 0, &[0], false)).0, 11);
    }

    /// Extended seqs are whatever str0m made of the sharer's numbers: arithmetic on
    /// them wraps, so no value panics a debug build (the embedded forwarder).
    #[test]
    fn extreme_extended_seqs_never_panic() {
        let mut s = LayerSelect::new(None);
        assert_eq!(fwd(s.on_packet(None, 7, 1 << 63, 0, &[0], false)).0, 0);
        assert_eq!(fwd(s.on_packet(None, 7, (1 << 63) + 1, 0, &[0], false)).0, 1);
        assert_eq!(fwd(s.on_packet(None, 7, u64::MAX, 0, &[0], false)).0, 2);
        assert_eq!(fwd(s.on_packet(None, 8, 5, 0, &[0], false)).0, 3);
    }

    /// A step of exactly the horizon either way is a new source, as documented.
    #[test]
    fn a_step_of_the_horizon_either_way_is_a_new_source() {
        let mut s = LayerSelect::new(None);
        assert_eq!(fwd(s.on_packet(None, 7, 40_000, 0, &[0], false)).0, 40_000);
        assert_eq!(fwd(s.on_packet(None, 7, 40_000 - 0x8000, 0, &[0], false)).0, 40_001);
        assert_eq!(fwd(s.on_packet(None, 7, 40_000 - 0x8000 + 1 + 0x8000, 0, &[0], false)).0, 40_002);
        assert_eq!(
            fwd(s.on_packet(None, 7, 40_001 + 0x7FFF, 0, &[0], false)).0,
            40_002 + 0x7FFF,
            "one short of the horizon is loss, never a new source"
        );
    }

    /// A late packet of the new layer from before its switch keyframe would be
    /// numbered into the old layer's numbers: it drops.
    #[test]
    fn a_late_packet_from_before_a_switch_never_reuses_a_number() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 100, 3000, &vp8_key(50, 4, 2), true));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 101, 6000, &vp8_delta(51, 4, 2), true));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 102, 9000, &vp8_delta(52, 4, 2), true));
        s.set_desired(Some(rid(RID_LOW)));
        let (seq, _, _) =
            fwd(s.on_packet(Some(rid(RID_LOW)), 2, 901, 512_000, &vp8_key(8, 2, 1), true));
        assert_eq!(seq, 103);
        assert_eq!(
            s.on_packet(Some(rid(RID_LOW)), 2, 900, 509_000, &vp8_delta(7, 2, 1), true),
            Verdict::Drop,
            "it would have been 102, the old layer's last number"
        );
        assert_eq!(fwd(s.on_packet(Some(rid(RID_LOW)), 2, 902, 515_000, &vp8_delta(9, 2, 1), true)).0, 104);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_layer_paused_while_another_flows_is_seen_within_a_third_of_a_second() {
        let t0 = Instant::now();
        let mut w = PauseWatch::new();
        w.on_seen(t0);
        w.on_forwarded(t0);
        for _ in 0..12 {
            w.on_other_frame();
        }
        assert!(!w.starving(t0 + ms(200)), "a short gap is not a pause");
        assert!(w.starving(t0 + ms(320)));
    }

    #[test]
    fn a_still_share_or_a_few_dropped_frames_never_read_as_a_pause() {
        let t0 = Instant::now();
        let mut w = PauseWatch::new();
        w.on_seen(t0);
        w.on_forwarded(t0);
        for _ in 0..PauseWatch::OTHER_FRAMES - 1 {
            w.on_other_frame();
        }
        assert!(!w.starving(t0 + ms(2000)), "the other layer barely moved");
        assert!(w.starving(t0 + ms(2600)), "it kept moving and ours did not: dry");
    }

    #[test]
    fn our_layer_flowing_resets_the_count() {
        let t0 = Instant::now();
        let mut w = PauseWatch::new();
        w.on_seen(t0);
        for i in 0..100u64 {
            w.on_other_frame();
            w.on_forwarded(t0 + ms(i * 16));
        }
        assert!(!w.starving(t0 + ms(1700)));
    }

    #[test]
    fn a_layer_that_never_started_waits_a_second() {
        let t0 = Instant::now();
        let mut w = PauseWatch::new();
        assert!(!w.starving(t0 + ms(5000)), "nothing seen, nothing to judge");
        w.on_seen(t0);
        for _ in 0..30 {
            w.on_other_frame();
        }
        assert!(!w.starving(t0 + ms(900)));
        assert!(w.starving(t0 + ms(1000)));
    }

    #[test]
    fn a_switch_starts_the_quiet_time_over() {
        let t0 = Instant::now();
        let mut w = PauseWatch::new();
        w.on_seen(t0);
        w.on_forwarded(t0);
        for _ in 0..20 {
            w.on_other_frame();
        }
        assert!(w.starving(t0 + ms(400)));
        w.on_switch(t0 + ms(400));
        assert!(!w.starving(t0 + ms(800)), "the new layer's keyframe is on its way");
    }

    /// At 60 fps a climb-back stitches the new layer one 60 fps frame on, not two.
    #[test]
    fn an_up_switch_steps_one_frame_of_the_streams_own_rate() {
        let t0 = Instant::now();
        let mut s = LayerSelect::new(Some(rid(RID_LOW)));
        fwd(s.on_packet_at(t0, Some(rid(RID_LOW)), 2, 10, 1500, &vp8_key(1, 1, 0), true));
        fwd(s.on_packet_at(t0 + ms(16), Some(rid(RID_LOW)), 2, 11, 3000, &vp8_delta(2, 1, 0), true));
        s.set_desired(Some(rid(RID_FULL)));
        let (_, ts, _) =
            fwd(s.on_packet_at(t0 + ms(18), Some(rid(RID_FULL)), 1, 500, 777_000, &vp8_key(9, 3, 1), true));
        assert_eq!(ts, 3000 + 1500);
    }

    /// After a pause the new layer lands as late as it really is, so the viewer
    /// schedules it now instead of in the past (`Frame scheduled out of order`).
    #[test]
    fn a_switch_after_a_pause_advances_ts_by_the_time_that_passed() {
        let t0 = Instant::now();
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        fwd(s.on_packet_at(t0, Some(rid(RID_FULL)), 1, 10, 1500, &vp8_key(1, 1, 0), true));
        fwd(s.on_packet_at(t0 + ms(16), Some(rid(RID_FULL)), 1, 11, 3000, &vp8_delta(2, 1, 0), true));
        s.set_desired(Some(rid(RID_LOW)));
        let (_, ts, _) =
            fwd(s.on_packet_at(t0 + ms(316), Some(rid(RID_LOW)), 2, 900, 55_000, &vp8_key(7, 2, 1), true));
        assert_eq!(ts, 3000 + 27_000);
    }

    /// A phone's still screen sends nothing on EITHER layer: ours being quiet while
    /// no other layer delivered a frame is no pause and no dry layer.
    #[test]
    fn quiet_while_every_other_layer_is_quiet_is_not_dry() {
        let t0 = Instant::now();
        let mut w = PauseWatch::new();
        w.on_seen(t0);
        w.on_forwarded(t0);
        assert!(!w.starving(t0 + ms(3000)), "no other layer delivered a single frame meanwhile");
    }

    /// Drives one leg's policy and selector on a fixed clock: `frame` sends one
    /// single-packet frame of a layer at `t` ms (a keyframe when `key`).
    struct Bench {
        t0: Instant,
        policy: LayerPolicy,
        select: LayerSelect,
        asks: Vec<(u64, Option<Rid>)>,
        seq: [u64; 2],
        pid: [u16; 2],
    }

    impl Bench {
        fn new(ideal: &str, desired: &str) -> Self {
            let t0 = Instant::now();
            Self {
                t0,
                policy: LayerPolicy::new(rid(ideal), t0),
                select: LayerSelect::new(Some(rid(desired))),
                asks: Vec::new(),
                seq: [100, 5000],
                pid: [10, 900],
            }
        }

        fn frame(&mut self, t_us: u64, layer: &str, key: bool) {
            let now = self.t0 + Duration::from_micros(t_us);
            let i = usize::from(layer == RID_LOW);
            let r = Some(rid(layer));
            let asks = &mut self.asks;
            self.policy.on_packet(now, r, &mut self.select, |a| asks.push((t_us / 1000, a)));
            let p = if key { vp8_key(self.pid[i], 1, 0) } else { vp8_delta(self.pid[i], 1, 0) };
            let ts = (t_us * 9 / 100) as u32;
            let v = self.select.on_packet_at(now, r, i as u32 + 1, self.seq[i], ts, &p, true);
            let forwarded = matches!(v, Verdict::Forward { .. });
            self.policy.on_verdict(now, r, true, forwarded, &mut self.select);
            self.seq[i] += 1;
            self.pid[i] = (self.pid[i] + 1) & 0x7FFF;
        }

        fn first_ask(&self, layer: &str) -> Option<u64> {
            self.asks.iter().find(|(_, a)| *a == Some(rid(layer))).map(|(t, _)| *t)
        }
    }

    /// 60 fps, in microseconds.
    const FRAME_US: u64 = 16_667;

    /// The policy runs often enough that a paused layer is left within ~400 ms of
    /// its last frame (a 500 ms cadence takes up to 800 ms).
    #[test]
    fn a_paused_layer_is_left_within_a_tenth_of_a_second_of_the_pause_rule() {
        let mut b = Bench::new(RID_FULL, RID_FULL);
        let mut last_f = 0;
        for k in 0..240u64 {
            let t = k * FRAME_US;
            b.frame(t, RID_LOW, k == 0);
            if t < 1_000_000 {
                b.frame(t + 1, RID_FULL, k == 0);
                last_f = t / 1000;
            }
        }
        assert_eq!(b.select.current(), Some(rid(RID_FULL)));
        let asked = b.first_ask(RID_LOW).expect("the leg never left the paused layer");
        // 300 ms rule + 100 ms cadence + one frame, as numbers: a limit built from the
        // constants would follow whatever they are changed to.
        let limit = last_f + 417;
        assert!(asked <= limit, "left at {asked} ms, the full layer's last frame was at {last_f} ms");
        assert!(asked >= last_f + PauseWatch::PAUSED_AFTER.as_millis() as u64, "left before the pause rule");
    }

    /// A hiccup on the full layer shorter than the low layer's keyframe round trip:
    /// the full layer coming back keeps the viewer on it.
    #[test]
    fn the_left_layer_resuming_before_the_new_keyframe_cancels_the_fallback() {
        let mut b = Bench::new(RID_FULL, RID_FULL);
        let mut t = 0;
        for k in 0..60u64 {
            t = k * FRAME_US;
            b.frame(t, RID_LOW, k == 0);
            b.frame(t + 1, RID_FULL, k == 0);
        }
        // The full layer pauses; the low one sends deltas only (its keyframe is late).
        while b.first_ask(RID_LOW).is_none() {
            assert!(t < 10_000_000, "the leg never left the paused layer");
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
        }
        assert_eq!(b.select.desired(), Some(rid(RID_LOW)));
        t += FRAME_US;
        b.frame(t, RID_LOW, false);
        b.frame(t + 1, RID_FULL, false);
        assert!(b.select.switch_pending(), "one frame of the left layer may be a straggler");
        t += FRAME_US;
        b.frame(t, RID_LOW, false);
        b.frame(t + 1, RID_FULL, false);
        assert_eq!(b.select.desired(), Some(rid(RID_FULL)), "the full layer came back");
        assert!(!b.select.switch_pending());
        // The low layer's keyframe lands late: the leg stays on the full layer.
        t += FRAME_US;
        b.frame(t, RID_LOW, true);
        b.frame(t + 1, RID_FULL, false);
        assert_eq!(b.select.current(), Some(rid(RID_FULL)));
    }

    /// A cancelled fallback leaves the climb-back gate as it was: a hiccup right
    /// after a climb-back must not make the next one wait three times as long.
    #[test]
    fn a_cancelled_fallback_leaves_the_climb_back_gate_as_it_was() {
        let mut b = Bench::new(RID_FULL, RID_FULL);
        b.policy.gate.on_upgrade(b.t0);
        let mut t = 0;
        for k in 0..30u64 {
            t = k * FRAME_US;
            b.frame(t, RID_LOW, k == 0);
            b.frame(t + 1, RID_FULL, k == 0);
        }
        while b.first_ask(RID_LOW).is_none() {
            assert!(t < 10_000_000, "the leg never left the paused layer");
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
        }
        assert_eq!(b.policy.gate.required(), UpgradeGate::BASE * 3, "the fallback counted as a failed climb-back");
        for _ in 0..2 {
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
            b.frame(t + 1, RID_FULL, false);
        }
        assert_eq!(b.select.desired(), Some(rid(RID_FULL)));
        assert_eq!(b.policy.gate.required(), UpgradeGate::BASE);
    }

    /// Once the new layer's keyframe landed, the old layer coming back is a normal
    /// climb-back case for the gate, never a cancel.
    #[test]
    fn a_completed_fallback_is_never_cancelled() {
        let mut b = Bench::new(RID_FULL, RID_FULL);
        let mut t = 0;
        for k in 0..30u64 {
            t = k * FRAME_US;
            b.frame(t, RID_LOW, k == 0);
            b.frame(t + 1, RID_FULL, k == 0);
        }
        while b.first_ask(RID_LOW).is_none() {
            assert!(t < 10_000_000, "the leg never left the paused layer");
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
        }
        t += FRAME_US;
        b.frame(t, RID_LOW, true);
        assert_eq!(b.select.current(), Some(rid(RID_LOW)));
        for _ in 0..5 {
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
            b.frame(t + 1, RID_FULL, false);
        }
        assert_eq!(b.select.desired(), Some(rid(RID_LOW)), "the climb-back waits for its gate");
    }

    /// A pause under a second leaves no gap in the full layer's flow mark by itself,
    /// so the fallback must restart it: else the leg climbs straight back.
    #[test]
    fn a_short_pause_after_a_long_flow_still_waits_for_the_gate() {
        let mut b = Bench::new(RID_FULL, RID_FULL);
        let mut t = 0;
        for k in 0..360u64 {
            t = k * FRAME_US;
            b.frame(t, RID_LOW, k == 0);
            b.frame(t + 1, RID_FULL, k == 0);
        }
        let last_f = t;
        while b.first_ask(RID_LOW).is_none() {
            assert!(t < last_f + 1_000_000, "the leg never left the paused layer");
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
        }
        while t < last_f + 700_000 {
            t += FRAME_US;
            b.frame(t, RID_LOW, b.select.switch_pending());
        }
        assert_eq!(b.select.current(), Some(rid(RID_LOW)));
        let resumed = t;
        while t < resumed + 4_500_000 {
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
            b.frame(t + 1, RID_FULL, false);
        }
        assert_eq!(b.select.desired(), Some(rid(RID_LOW)), "climbed back before the 5 s gate");
        while t < resumed + 5_500_000 {
            t += FRAME_US;
            b.frame(t, RID_LOW, false);
            b.frame(t + 1, RID_FULL, false);
        }
        assert_eq!(b.select.desired(), Some(rid(RID_FULL)), "never climbed back");
    }

    /// The climb-back asks only for a layer that delivered a moment ago: one quiet
    /// for a third of a second may be paused, and the leg would wait on it.
    #[test]
    fn the_climb_back_needs_the_full_layer_fresh() {
        let mut b = Bench::new(RID_FULL, RID_LOW);
        let stop_f = 4_600_000;
        let mut k = 0u64;
        loop {
            let t = k * FRAME_US;
            if t > 5_500_000 {
                break;
            }
            b.frame(t, RID_LOW, k == 0);
            if t < stop_f {
                b.frame(t + 1, RID_FULL, k == 0);
            }
            k += 1;
        }
        assert_eq!(b.first_ask(RID_FULL), None, "asked a layer quiet for {} ms", 5_500 - stop_f / 1000);
    }

    /// The climb-back itself still happens once the full layer held its gate.
    #[test]
    fn the_climb_back_happens_after_the_gate() {
        let mut b = Bench::new(RID_FULL, RID_LOW);
        for k in 0..400u64 {
            let t = k * FRAME_US;
            b.frame(t, RID_LOW, k == 0);
            b.frame(t + 1, RID_FULL, k == 0);
        }
        let asked = b.first_ask(RID_FULL).expect("never climbed back");
        assert!(asked >= UpgradeGate::BASE.as_millis() as u64, "climbed back at {asked} ms");
    }

    /// A viewer's keyframe ask mid-switch goes to every layer.
    #[test]
    fn a_viewer_keyframe_ask_mid_switch_names_no_single_layer() {
        let mut s = LayerSelect::new(Some(rid(RID_FULL)));
        fwd(s.on_packet(Some(rid(RID_FULL)), 1, 10, 1500, &vp8_key(1, 1, 0), true));
        assert_eq!(LayerPolicy::keyframe_target(&s), Some(rid(RID_FULL)));
        s.set_desired(Some(rid(RID_LOW)));
        assert_eq!(LayerPolicy::keyframe_target(&s), None);
        let idle = LayerSelect::new(Some(rid(RID_LOW)));
        assert_eq!(LayerPolicy::keyframe_target(&idle), Some(rid(RID_LOW)));
    }
}
