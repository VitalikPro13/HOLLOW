//! Per-stream state: one ingest leg fanning SFrame-ciphertext RTP to N egress legs,
//! plus the PLI aggregation task and aggregate counters. Zero metadata logging: the
//! only observable per-stream state is the aggregate packet and byte counters,
//! never per-viewer timing or identity.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::format::CodecSpec;
use str0m::media::{Pt, Rid};
use str0m::rtp::RtpPacket;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::hollow_log;
use crate::node::types::StreamOrigin;

use super::leg::LegCmd;

/// The least time between two rounds of keyframe asks upstream.
const PLI_INTERVAL: Duration = Duration::from_secs(1);
/// The least time after a round that reached no source, as when the ingest connected
/// but its stream has not started: viewers repeat their asks as fast as they like.
const PLI_RETRY: Duration = Duration::from_millis(100);
/// How long the leg may take to say whether an ask went out.
const PLI_ANSWER: Duration = Duration::from_secs(1);

/// Asks `leg` for a keyframe on each of `rids`; false when none of the asks went out.
/// A leg too slow to say counts as asked, since it may be asking right now.
async fn ask_keyframes(leg: &mpsc::UnboundedSender<LegCmd>, rids: Vec<Option<Rid>>) -> bool {
    let mut answers = Vec::new();
    for rid in rids {
        let (sent, was_sent) = oneshot::channel();
        let _ = leg.send(LegCmd::RequestKeyframe(rid, sent));
        answers.push(was_sent);
    }
    let any_sent = async {
        let mut any = false;
        for answer in answers {
            any |= answer.await.unwrap_or(false);
        }
        any
    };
    tokio::time::timeout(PLI_ANSWER, any_sent).await.unwrap_or(true)
}

/// One fanned-out packet. The ingest pump resolves each packet's simulcast layer
/// ONCE from str0m's SSRC-rid mapping, which outlives the RID header extension the
/// sender stops emitting after RTCP; `None` = a non-simulcast source.
pub(crate) type FanPkt = (Arc<RtpPacket>, Option<Rid>);

/// Streams key on the full origin triple — `(peer, kind, stream)` — never on
/// "originator is in the viewer mesh" (conference broadcast, locked decision 7).
pub(crate) type StreamKey = (String, String, String);

pub(crate) fn stream_key(o: &StreamOrigin) -> StreamKey {
    (o.peer.clone(), o.kind.clone(), o.stream.clone())
}

/// The shared fabric between a stream's legs (spike `Wiring`, per-stream now).
pub(crate) struct StreamWiring {
    /// ingest -> every egress leg (spike-proven capacity 512).
    pub fanout_tx: broadcast::Sender<FanPkt>,
    /// egress -> PLI aggregation task. `Some(rid)` targets one layer's source, `None`
    /// asks on every source seen, which is safe because the aggregator coalesces.
    pub kf_tx: mpsc::UnboundedSender<Option<Rid>>,
    /// The ingest leg's negotiated payload types: (pt, codec, clock_rate).
    /// Egress legs translate each packet's PT to their own numbering.
    pub ingest_params: std::sync::Mutex<Vec<(Pt, CodecSpec)>>,
}

/// Aggregate counters — the only thing the forwarder ever logs about a stream.
#[derive(Default)]
pub(crate) struct StreamCounters {
    pub ingest_pkts: AtomicU64,
    pub ingest_bytes: AtomicU64,
    pub egress_bytes: AtomicU64,
}

/// A running leg task (ingest or egress).
pub(crate) struct LegHandle {
    pub cmd_tx: mpsc::UnboundedSender<LegCmd>,
    pub task: tokio::task::JoinHandle<()>,
    pub port: u16,
    pub connected: Arc<AtomicBool>,
    pub spawned_at: Instant,
}

impl LegHandle {
    pub(crate) fn shut_down(&self) {
        let _ = self.cmd_tx.send(LegCmd::Shutdown);
        self.task.abort();
    }
}

pub(crate) struct StreamState {
    pub origin: StreamOrigin,
    /// The Olm-authenticated registrant, always == origin.peer (admission enforces
    /// it), kept separately so ownership checks survive any origin evolution.
    pub owner: String,
    pub allowlist: HashSet<String>,
    /// Viewers the sharer wants on the LOW layer, applied when a viewer's egress leg
    /// spawns; a later register refresh changes FUTURE attaches only.
    pub low_viewers: HashSet<String>,
    /// Feeder election: the ONE peer the OWNER delegated to supply this stream's
    /// ingest in its place (empty = nobody). Set only from an owner-authored register,
    /// and it grants SUPPLY only, never authority.
    pub feeder: String,
    pub ingest: Option<LegHandle>,
    /// viewer peer_id -> egress leg.
    pub egress: HashMap<String, LegHandle>,
    pub wiring: Arc<StreamWiring>,
    pub counters: Arc<StreamCounters>,
    /// The ingest leg's command sender, shared with the PLI aggregation task
    /// (the leg may not exist yet / may be replaced by a re-offer).
    pub ingest_cmd: Arc<tokio::sync::Mutex<Option<mpsc::UnboundedSender<LegCmd>>>>,
    /// The owner's room presence was lost while the stream still carried live media.
    /// The engine's sweep removes the stream once the media legs dry up: presence
    /// events alone must never kill live forwarding.
    pub owner_gone: bool,
    pli_task: tokio::task::JoinHandle<()>,
}

impl StreamState {
    /// Create the stream shell (no legs yet) and spawn its PLI aggregation task, which
    /// dedupes egress keyframe requests to at most one round of PLIs a second upstream.
    pub(crate) fn new(origin: StreamOrigin, owner: String, allowlist: HashSet<String>) -> Self {
        let (fanout_tx, _) = broadcast::channel::<FanPkt>(512);
        let (kf_tx, mut kf_rx) = mpsc::unbounded_channel::<Option<Rid>>();
        let wiring = Arc::new(StreamWiring {
            fanout_tx,
            kf_tx,
            ingest_params: std::sync::Mutex::new(Vec::new()),
        });
        let ingest_cmd: Arc<tokio::sync::Mutex<Option<mpsc::UnboundedSender<LegCmd>>>> =
            Arc::new(tokio::sync::Mutex::new(None));

        let pli_task = {
            let ingest_cmd = ingest_cmd.clone();
            tokio::spawn(async move {
                let mut next = tokio::time::Instant::now();
                while let Some(first) = kf_rx.recv().await {
                    // COALESCE, never drop. Rate limiting upstream matters (k viewers must
                    // not become k PLIs), but discarding a request inside the window can
                    // discard the ONLY one that mattered and leave a viewer black for
                    // minutes. Collapse per LAYER: layers are independent encoders.
                    tokio::time::sleep_until(next).await;
                    let mut rids: Vec<Option<Rid>> = vec![first];
                    while let Ok(r) = kf_rx.try_recv() {
                        if !rids.contains(&r) {
                            rids.push(r);
                        }
                    }
                    // A layer-less request already covers every source.
                    if rids.contains(&None) {
                        rids = vec![None];
                    }
                    // Cloned out: the engine takes this lock to replace an ingest, so it
                    // is never held while the leg answers.
                    let leg = ingest_cmd.lock().await.clone();
                    let asked = match leg {
                        Some(leg) => ask_keyframes(&leg, rids).await,
                        None => {
                            hollow_log!(
                                "[HOLLOW-FWD] keyframe request dropped — no ingest leg on this stream"
                            );
                            false
                        }
                    };
                    let pause = if asked { PLI_INTERVAL } else { PLI_RETRY };
                    next = tokio::time::Instant::now() + pause;
                }
            })
        };

        Self {
            origin,
            owner,
            allowlist,
            low_viewers: HashSet::new(),
            feeder: String::new(),
            ingest: None,
            egress: HashMap::new(),
            wiring,
            counters: Arc::new(StreamCounters::default()),
            ingest_cmd,
            owner_gone: false,
            pli_task,
        }
    }

    /// Any ICE-connected media leg? While true, presence loss may not tear this
    /// stream down: leg death is the only truth.
    pub(crate) fn has_live_media(&self) -> bool {
        self.ingest
            .as_ref()
            .is_some_and(|l| l.connected.load(Ordering::Relaxed))
            || self
                .egress
                .values()
                .any(|l| l.connected.load(Ordering::Relaxed))
    }

    /// Tear the whole stream down, returning the ports the legs held so the allocator
    /// can reclaim them.
    pub(crate) fn shut_down(self) -> Vec<u16> {
        let mut ports = Vec::new();
        if let Some(leg) = &self.ingest {
            leg.shut_down();
            ports.push(leg.port);
        }
        for leg in self.egress.values() {
            leg.shut_down();
            ports.push(leg.port);
        }
        self.pli_task.abort();
        hollow_log!(
            "[HOLLOW-FWD] stream closed: {} pkts in, {} bytes in, {} bytes out",
            self.counters.ingest_pkts.load(Ordering::Relaxed),
            self.counters.ingest_bytes.load(Ordering::Relaxed),
            self.counters.egress_bytes.load(Ordering::Relaxed),
        );
        ports
    }
}

#[cfg(test)]
mod keyframe_ask_tests {
    use super::*;

    type Leg = mpsc::UnboundedReceiver<LegCmd>;

    async fn stream_with_leg() -> (StreamState, Leg) {
        let origin = StreamOrigin { peer: "o".into(), kind: "screen".into(), stream: "s".into() };
        let s = StreamState::new(origin, "o".into(), HashSet::new());
        let leg = new_leg(&s).await;
        (s, leg)
    }

    /// Replaces the stream's ingest, as the engine does.
    async fn new_leg(s: &StreamState) -> Leg {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut slot = tokio::time::timeout(Duration::from_millis(500), s.ingest_cmd.lock())
            .await
            .expect("the engine waits for a leg's answer");
        *slot = Some(tx);
        rx
    }

    fn ask(s: &StreamState) {
        s.wiring.kf_tx.send(None).unwrap();
    }

    async fn next(leg: &mut Leg, within: Duration) -> Option<oneshot::Sender<bool>> {
        match tokio::time::timeout(within, leg.recv()).await.ok()?? {
            LegCmd::RequestKeyframe(_, sent) => Some(sent),
            _ => panic!("not a keyframe ask"),
        }
    }

    /// Viewers that ask all the time, for `d`; how many rounds reached the leg and the
    /// shortest time from one answer to the next round.
    async fn flood(s: &StreamState, leg: &mut Leg, d: Duration, took: Duration, sent: bool) -> (usize, Duration) {
        let kf = s.wiring.kf_tx.clone();
        let asking = tokio::spawn(async move {
            while kf.send(None).is_ok() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let (end, mut n, mut least, mut answered) = (Instant::now() + d, 0, d, None::<Instant>);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Some(answer) = next(leg, left).await else { break };
            n += 1;
            least = answered.map_or(least, |t| least.min(t.elapsed()));
            tokio::time::sleep(took).await;
            answered = Some(Instant::now());
            let _ = answer.send(sent);
        }
        asking.abort();
        (n, least)
    }

    /// The hole of over a second when a viewer moved to its own engine: the ingest
    /// connects, its stream has not started, and the ask that failed used up the second.
    #[tokio::test]
    async fn an_ask_that_went_nowhere_costs_the_next_one_no_second() {
        let (s, mut leg) = stream_with_leg().await;
        ask(&s);
        next(&mut leg, PLI_INTERVAL).await.unwrap().send(false).unwrap();
        ask(&s);
        assert!(next(&mut leg, Duration::from_millis(600)).await.is_some(), "the next ask waits out the limit");
        s.shut_down();
    }

    #[tokio::test]
    async fn an_ask_with_no_ingest_yet_costs_the_next_one_no_second() {
        let (s, leg) = stream_with_leg().await;
        drop(leg);
        *s.ingest_cmd.lock().await = None;
        ask(&s);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut leg = new_leg(&s).await;
        ask(&s);
        assert!(next(&mut leg, Duration::from_millis(600)).await.is_some());
        s.shut_down();
    }

    #[tokio::test]
    async fn one_round_a_second_goes_upstream_however_slowly_the_leg_answers() {
        for took in [Duration::ZERO, Duration::from_millis(300)] {
            let (s, mut leg) = stream_with_leg().await;
            let (n, least) = flood(&s, &mut leg, Duration::from_millis(2500), took, true).await;
            assert!((2..=3).contains(&n), "{n} rounds in 2.5 s");
            assert!(least >= Duration::from_millis(990), "two rounds {least:?} apart");
            s.shut_down();
        }
    }

    #[tokio::test]
    async fn asks_that_keep_failing_pause_between_rounds() {
        let (s, mut leg) = stream_with_leg().await;
        let (n, least) = flood(&s, &mut leg, Duration::from_secs(1), Duration::ZERO, false).await;
        assert!((3..=11).contains(&n), "{n} rounds in 1 s");
        assert!(least >= Duration::from_millis(95), "two failed rounds {least:?} apart");
        s.shut_down();
    }

    /// A leg that takes the ask and says nothing: the engine can replace it meanwhile,
    /// the ask is called off, and the next one reaches the new leg.
    #[tokio::test]
    async fn a_silent_leg_holds_neither_the_engine_nor_the_next_ask() {
        let (s, mut silent) = stream_with_leg().await;
        ask(&s);
        let unanswered = next(&mut silent, PLI_INTERVAL).await.unwrap();
        let mut fresh = new_leg(&s).await;
        ask(&s);
        assert!(next(&mut fresh, Duration::from_millis(1500)).await.is_none(), "it may be asking right now");
        assert!(next(&mut fresh, Duration::from_secs(3)).await.is_some(), "one silent leg stops every ask");
        assert!(unanswered.is_closed(), "a leg that wakes up would send it late");
        s.shut_down();
    }

    /// A leg that ends with the ask in its hands, or still in its queue.
    #[tokio::test]
    async fn a_leg_that_ends_during_an_ask_costs_the_next_one_no_second() {
        for taken in [true, false] {
            let (s, mut dying) = stream_with_leg().await;
            ask(&s);
            let held = if taken { next(&mut dying, PLI_INTERVAL).await } else { None };
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop((held, dying));
            let mut fresh = new_leg(&s).await;
            ask(&s);
            assert!(next(&mut fresh, Duration::from_millis(600)).await.is_some(), "taken: {taken}");
            s.shut_down();
        }
    }
}
