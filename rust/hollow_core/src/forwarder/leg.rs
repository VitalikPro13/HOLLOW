//! One WebRTC leg (ingest or egress): the sans-IO str0m pump.
//!
//! Invariants that are load-bearing and easy to undo: WSAECONNRESET is tolerated
//! on BOTH UDP send and recv (a bounced ICE check's ICMP error surfaces on a later
//! call and otherwise kills a Windows leg right after "ICE Connected");
//! `Event::MediaAdded` fires only for REMOTELY-added media, so an egress leg holds
//! its own video line by the `Mid` from `add_media()`; packets pass through with the
//! timestamp and the seq's low 16 bits untouched but the ingest's ROLLOVERS dropped
//! (a viewer's SRTP starts at ROC 0, #202), and `.nackable(true)`, so str0m's own RTX
//! cache serves egress NACKs; and PT translation is by full codec spec, never codec name.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::format::{Codec, CodecSpec};
use str0m::media::{Direction, MediaKind, Mid, Pt, Rid};
use str0m::rtp::{RtpWrite, Ssrc};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

use crate::hollow_log;

use super::simulcast::{LayerPolicy, LayerSelect, Verdict, RID_FULL, RID_LOW};
use super::stream::{StreamCounters, StreamWiring};

/// Commands into a leg's pump.
pub(crate) enum LegCmd {
    /// Ingest leg: a complete SDP offer arrived from the sharer — answer it.
    AcceptOffer(String, oneshot::Sender<Result<String, String>>),
    /// Egress leg: the viewer answered our offer.
    AcceptAnswer(String),
    /// Ingest leg: a downstream viewer wants a keyframe, pre-aggregated by the
    /// stream's 1 s min-interval task. `Some(rid)` targets that simulcast layer's
    /// source, `None` or an unknown rid every source seen. Answers whether an ask
    /// went out; skipped once the asker stopped waiting, so a stalled leg never
    /// sends a backlog.
    RequestKeyframe(Option<Rid>, oneshot::Sender<bool>),
    /// Engine-initiated teardown.
    Shutdown,
}

/// Why the pump ended — reported to the engine so it can drop the leg handle.
pub(crate) struct LegEnded {
    pub stream: super::stream::StreamKey,
    /// `None` = the ingest leg; `Some(viewer)` = that viewer's egress leg.
    pub viewer: Option<String>,
}

/// What this leg advertises in its SDP (built by the engine per leg).
#[derive(Clone, Copy)]
pub(crate) struct Advertise {
    /// The primary advertised address, and what `Receive::destination` reports for
    /// every inbound datagram: str0m matches it against local candidates and the
    /// socket binds 0.0.0.0, so `local_addr()` never matches.
    pub host: SocketAddr,
    /// STUN server for embedded mode: the leg discovers its NAT mapping and
    /// advertises it as a SECOND host candidate. `None` on the VPS.
    pub stun: Option<SocketAddr>,
}

/// Build an rtp-mode Rtc advertising the leg's candidates. `mapped` is the socket's
/// STUN-discovered NAT mapping (embedded forwarders only), advertised as a second
/// HOST candidate: the remote sends checks to it and the reply comes from the same
/// socket, exactly as the VPS advertises an address it does not literally bind.
fn build_rtc(adv: Advertise, mapped: Option<SocketAddr>) -> Result<Rtc, String> {
    let mut rtc = Rtc::builder().set_rtp_mode(true).build(Instant::now());
    let cand = Candidate::host(adv.host, "udp").map_err(|e| e.to_string())?;
    rtc.add_local_candidate(cand);
    if let Some(m) = mapped {
        if m != adv.host {
            match Candidate::host(m, "udp") {
                Ok(c) => {
                    rtc.add_local_candidate(c);
                }
                Err(e) => hollow_log!("[HOLLOW-FWD] mapped candidate rejected: {e}"),
            }
        }
    }
    Ok(rtc)
}

/// Embedded mode: discover the socket's NAT mapping before building the Rtc. Runs
/// inside the leg task so the engine loop never blocks on it (~1.2 s worst case).
async fn discover_mapped(socket: &UdpSocket, adv: Advertise) -> Option<SocketAddr> {
    let stun = adv.stun?;
    super::stun::discover_mapped_addr(socket, stun).await
}

/// Run an ingest leg on an already-bound socket: answer the sharer's offer, fan
/// every RtpPacket into the stream, forward aggregated keyframe requests upstream.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_ingest_leg(
    socket: UdpSocket,
    adv: Advertise,
    cmd_rx: mpsc::UnboundedReceiver<LegCmd>,
    wiring: Arc<StreamWiring>,
    counters: Arc<StreamCounters>,
    connected: Arc<AtomicBool>,
    ended: LegEnded,
    ended_tx: mpsc::UnboundedSender<LegEnded>,
) {
    let mapped = discover_mapped(&socket, adv).await;
    let mut rtc = match build_rtc(adv, mapped) {
        Ok(r) => r,
        Err(e) => {
            hollow_log!("[HOLLOW-FWD] ingest leg rtc build failed: {e}");
            let _ = ended_tx.send(ended);
            return;
        }
    };
    hollow_log!("[HOLLOW-FWD] ingest leg up (udp :{})", adv.host.port());
    if let Err(e) = pump(
        &mut rtc, socket, adv.host, cmd_rx, wiring, counters, connected, true, false, None, None,
    )
    .await
    {
        // Aggregate-only: which stream died, never a peer identity.
        hollow_log!("[HOLLOW-FWD] ingest leg ended: {e}");
    }
    let _ = ended_tx.send(ended);
}

/// Run an egress leg: offer SendOnly video through the oneshot, then forward fanned
/// packets once the viewer answers. `want_low` = the sharer put it on the LOW layer.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_egress_leg(
    socket: UdpSocket,
    adv: Advertise,
    cmd_rx: mpsc::UnboundedReceiver<LegCmd>,
    wiring: Arc<StreamWiring>,
    counters: Arc<StreamCounters>,
    connected: Arc<AtomicBool>,
    want_low: bool,
    offer_tx: oneshot::Sender<Result<String, String>>,
    ended: LegEnded,
    ended_tx: mpsc::UnboundedSender<LegEnded>,
) {
    let mapped = discover_mapped(&socket, adv).await;
    let mut rtc = match build_rtc(adv, mapped) {
        Ok(r) => r,
        Err(e) => {
            let _ = offer_tx.send(Err(e));
            let _ = ended_tx.send(ended);
            return;
        }
    };

    let mut sdp = rtc.sdp_api();
    // MediaAdded fires only for remotely-added media, so the mid is the only
    // handle to our own outgoing video line.
    let mid = sdp.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
    let Some((offer, pending)) = sdp.apply() else {
        let _ = offer_tx.send(Err("nothing to offer".into()));
        let _ = ended_tx.send(ended);
        return;
    };
    let offer_sdp = offer.to_sdp_string();
    hollow_log!(
        "[HOLLOW-FWD] egress leg up (udp :{}) — offer carries {} candidate line(s), {} byte(s)",
        adv.host.port(),
        offer_sdp.matches("a=candidate:").count(),
        offer_sdp.len()
    );
    let _ = offer_tx.send(Ok(offer_sdp));

    if let Err(e) = pump(
        &mut rtc, socket, adv.host, cmd_rx, wiring, counters, connected, false, want_low,
        Some(pending), Some(mid),
    )
    .await
    {
        hollow_log!("[HOLLOW-FWD] egress leg ended: {e}");
    }
    let _ = ended_tx.send(ended);
}

/// Translate an ingest-leg PT to the egress leg's PT for the SAME codec
/// configuration; the two SDP negotiations number payload types independently.
///
/// The FULL `CodecSpec` must match, format params included, with (codec,
/// clock_rate) only as a last resort: VP9 appears twice in one PT space (profile-id
/// 0 and 2) and H264 seven times, so a codec-name match can relabel profile-0 VP9
/// as profile-2, the decoder produces nothing, and the viewer sees a BLACK SCREEN.
pub(crate) fn map_pt(
    ingest: &[(Pt, CodecSpec)],
    egress: &[(Pt, CodecSpec)],
    pt: Pt,
) -> Option<Pt> {
    let (_, spec) = ingest.iter().find(|(p, _)| *p == pt)?;
    // Exact spec match (codec + clock rate + channels + format params).
    if let Some((p, _)) = egress.iter().find(|(_, s)| s == spec) {
        return Some(*p);
    }
    // Fallback: same codec + clock rate. A format mismatch may not decode, so the
    // caller logs it.
    egress
        .iter()
        .find(|(_, s)| s.codec == spec.codec && s.clock_rate == spec.clock_rate)
        .map(|(p, _)| *p)
}

/// Snapshot a leg's negotiated payload types as (pt, full spec) pairs.
fn pt_space(rtc: &Rtc) -> Vec<(Pt, CodecSpec)> {
    rtc.codec_config()
        .params()
        .iter()
        .map(|p| (p.pt(), p.spec()))
        .collect()
}

/// The shared sans-IO pump: drain poll_output, then select over UDP, commands,
/// fanout and timeout.
#[allow(clippy::too_many_arguments)]
async fn pump(
    rtc: &mut Rtc,
    socket: UdpSocket,
    public_addr: SocketAddr,
    mut cmd_rx: mpsc::UnboundedReceiver<LegCmd>,
    wiring: Arc<StreamWiring>,
    counters: Arc<StreamCounters>,
    connected: Arc<AtomicBool>,
    is_ingest: bool,
    want_low: bool,
    mut pending: Option<SdpPendingOffer>,
    egress_mid_init: Option<Mid>,
) -> Result<(), String> {
    let mut buf = vec![0u8; 2000];
    let mut fanout_rx = if is_ingest {
        None
    } else {
        Some(wiring.fanout_tx.subscribe())
    };
    let mut egress_mid: Option<Mid> = egress_mid_init;
    let mut ingest_mid: Option<Mid> = None;
    // ingest PT -> (egress PT, ingest codec is VP8) — the codec flag gates
    // the simulcast switch machinery (VP8-only descriptor rewrite).
    let mut pt_map: HashMap<Pt, (Option<Pt>, bool)> = HashMap::new();
    let mut warned_no_tx = false;
    let mut saw_inbound = false;
    // str0m's clock moves only on a timeout input. Under a running share a packet comes
    // before any sleep ends (a timer on Windows takes up to 16 ms), so a due timeout is
    // served here, once per wake-up, never left to the sleep alone.
    let mut served_timeout = false;
    // The ingest stream's SSRC, learned from its packets: `stream_rx_by_mid` can
    // miss (no MediaAdded yet, rid-less lookup), a seen SSRC always resolves.
    let mut ingest_ssrc: Option<Ssrc> = None;
    // Ingest: each source's simulcast layer, resolved once per SSRC because the RID
    // header extension stops arriving once RTCP establishes the SSRC.
    let mut ssrc_rids: HashMap<Ssrc, Option<Rid>> = HashMap::new();
    // Egress layer selection. The dry-layer fallback re-desires when the wanted
    // layer never flows, and the leg returns home once the ideal flows steadily.
    let ideal = Rid::from(if want_low { RID_LOW } else { RID_FULL });
    let mut select = LayerSelect::new(Some(ideal));
    let mut policy = LayerPolicy::new(ideal, Instant::now());
    let mut logged_layer: Option<Rid> = None;
    // CRITICAL: inbound packets must carry the ADVERTISED candidate address as their
    // destination. str0m matches `Receive.destination` against local candidates and the
    // socket binds 0.0.0.0, so local_addr makes it discard every inbound STUN check.
    let local = public_addr;

    loop {
        // Bounded outputs per pass: an egress leg fed by a live ingest would otherwise
        // never read its socket, i.e. never see the peer's ICE checks.
        let mut drained = 0u32;
        let deadline = loop {
            if drained >= 256 {
                break Instant::now() + Duration::from_millis(1);
            }
            drained += 1;
            match rtc.poll_output().map_err(|e| e.to_string())? {
                Output::Transmit(t) => {
                    // Windows UDP: sends can surface WSAECONNRESET from a PRIOR
                    // bounced datagram (an ICE check to a dead candidate). Not fatal.
                    if let Err(e) = socket.send_to(&t.contents, t.destination).await {
                        if e.kind() != std::io::ErrorKind::ConnectionReset {
                            return Err(e.to_string());
                        }
                    }
                }
                Output::Timeout(t) => break t,
                Output::Event(e) => match e {
                    Event::IceConnectionStateChange(s) => {
                        hollow_log!(
                            "[HOLLOW-FWD] {} leg ICE -> {s:?} (udp :{})",
                            if is_ingest { "ingest" } else { "egress" },
                            public_addr.port()
                        );
                        if s == IceConnectionState::Disconnected {
                            return Err("ICE disconnected".into());
                        }
                    }
                    Event::Connected => {
                        connected.store(true, Ordering::Relaxed);
                        hollow_log!(
                            "[HOLLOW-FWD] {} leg connected (udp :{})",
                            if is_ingest { "ingest" } else { "egress" },
                            public_addr.port()
                        );
                        // A freshly connected viewer needs an I-frame NOW rather than its own
                        // PLI; the stream's aggregator coalesces, so asking is idempotent.
                        if !is_ingest {
                            let _ = wiring.kf_tx.send(select.desired());
                        } else {
                            // A freshly connected INGEST may be a REPLACEMENT, leaving every
                            // egress leg mid-GOP, and encoders rarely emit a spontaneous keyframe.
                            let _ = wiring.kf_tx.send(None);
                        }
                    }
                    Event::MediaAdded(m) => {
                        if is_ingest {
                            ingest_mid = Some(m.mid);
                        } else {
                            egress_mid = Some(m.mid);
                        }
                    }
                    Event::RtpPacket(pkt) if is_ingest => {
                        counters.ingest_pkts.fetch_add(1, Ordering::Relaxed);
                        counters
                            .ingest_bytes
                            .fetch_add(pkt.payload.len() as u64, Ordering::Relaxed);
                        let ssrc = pkt.header.ssrc;
                        if ingest_ssrc != Some(ssrc) {
                            ingest_ssrc = Some(ssrc);
                        }
                        // Resolve the layer ONCE per SSRC, caching only positive hits so a
                        // late resolution can still land.
                        let rid = match ssrc_rids.get(&ssrc) {
                            Some(r) => *r,
                            None => {
                                let r = pkt.header.ext_vals.rid.or_else(|| {
                                    rtc.direct_api().stream_rx(&ssrc).and_then(|rx| rx.rid())
                                });
                                if let Some(r) = r {
                                    ssrc_rids.insert(ssrc, Some(r));
                                    // One line per layer, codec-plane only.
                                    hollow_log!(
                                        "[HOLLOW-FWD] ingest layer '{r}' mapped (ssrc {})",
                                        *ssrc
                                    );
                                }
                                r
                            }
                        };
                        let _ = wiring.fanout_tx.send((Arc::new(pkt), rid));
                    }
                    Event::KeyframeRequest(_) if !is_ingest => {
                        hollow_log!("[HOLLOW-FWD] egress leg asked for a keyframe");
                        let _ = wiring.kf_tx.send(LayerPolicy::keyframe_target(&select));
                    }
                    _ => {}
                },
            }
        };

        let now = Instant::now();
        if deadline <= now && !served_timeout {
            served_timeout = true;
            rtc.handle_input(Input::Timeout(now)).map_err(|e| e.to_string())?;
            continue;
        }
        served_timeout = false;

        let timeout = deadline
            .checked_duration_since(now)
            .unwrap_or(Duration::from_millis(1));

        tokio::select! {
            r = socket.recv_from(&mut buf) => {
                let (n, source) = match r {
                    Ok(v) => v,
                    // Windows UDP: a prior bounced send (ICMP port unreachable from an ICE
                    // check to a dead candidate) surfaces as WSAECONNRESET here. Not fatal.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                    Err(e) => return Err(e.to_string()),
                };
                // Decisive for a leg that never connects: did the peer's ICE checks
                // reach us at all? Source port only, no peer id, no payload.
                if !saw_inbound {
                    saw_inbound = true;
                    hollow_log!(
                        "[HOLLOW-FWD] {} leg first inbound datagram from :{} ({} bytes)",
                        if is_ingest { "ingest" } else { "egress" },
                        source.port(), n
                    );
                }
                let input = Input::Receive(
                    Instant::now(),
                    str0m::net::Receive::new(
                        str0m::net::Protocol::Udp,
                        source,
                        local,
                        &buf[..n],
                    ).map_err(|e| e.to_string())?,
                );
                rtc.handle_input(input).map_err(|e| e.to_string())?;
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { return Err("engine gone".into()) };
                match cmd {
                    LegCmd::AcceptOffer(sdp, reply) => {
                        let result = SdpOffer::from_sdp_string(&sdp)
                            .map_err(|e| e.to_string())
                            .and_then(|offer| {
                                rtc.sdp_api().accept_offer(offer).map_err(|e| e.to_string())
                            });
                        match result {
                            Ok(answer) => {
                                let _ = reply.send(Ok(answer.to_sdp_string()));
                                // Snapshot the ingest PT space for egress-side translation.
                                *wiring.ingest_params.lock().unwrap() = pt_space(rtc);
                            }
                            Err(e) => {
                                let _ = reply.send(Err(e.clone()));
                                return Err(format!("accept_offer failed: {e}"));
                            }
                        }
                    }
                    LegCmd::AcceptAnswer(sdp) => {
                        hollow_log!(
                            "[HOLLOW-FWD] egress leg answer in: {} candidate line(s), {} byte(s)",
                            sdp.matches("a=candidate:").count(), sdp.len()
                        );
                        let answer = SdpAnswer::from_sdp_string(&sdp).map_err(|e| e.to_string())?;
                        if let Some(p) = pending.take() {
                            rtc.sdp_api().accept_answer(p, answer).map_err(|e| e.to_string())?;
                        }
                    }
                    LegCmd::RequestKeyframe(rid, sent) => {
                        if sent.is_closed() {
                            continue;
                        }
                        // A viewer joining mid-stream can only start decoding at a keyframe and
                        // encoders rarely emit one, so a lost request costs it MINUTES of black.
                        let mut api = rtc.direct_api();
                        let pli = str0m::media::KeyframeRequestKind::Pli;
                        let target = rid.and_then(|r| {
                            ssrc_rids
                                .iter()
                                .find_map(|(s, or)| (*or == Some(r)).then_some(*s))
                        });
                        let how = if let Some(ssrc) = target {
                            api.stream_rx(&ssrc).map(|rx| {
                                rx.request_keyframe(pli);
                                "layer ssrc"
                            })
                        } else if !ssrc_rids.is_empty() {
                            let mut any = false;
                            let ssrcs: Vec<Ssrc> = ssrc_rids.keys().copied().collect();
                            for ssrc in ssrcs {
                                if let Some(rx) = api.stream_rx(&ssrc) {
                                    rx.request_keyframe(pli);
                                    any = true;
                                }
                            }
                            any.then_some("all seen ssrcs")
                        } else {
                            None
                        };
                        let how = how.or_else(|| {
                            ingest_mid
                                .and_then(|mid| api.stream_rx_by_mid(mid, None))
                                .map(|rx| {
                                    rx.request_keyframe(pli);
                                    "mid"
                                })
                        });
                        let how = how.or_else(|| {
                            ingest_ssrc
                                .and_then(|ssrc| api.stream_rx(&ssrc))
                                .map(|rx| {
                                    rx.request_keyframe(pli);
                                    "ssrc"
                                })
                        });
                        let _ = sent.send(how.is_some());
                        match how {
                            Some(h) => hollow_log!("[HOLLOW-FWD] PLI sent upstream (via {h})"),
                            None => hollow_log!(
                                "[HOLLOW-FWD] PLI NOT sent — no ingest StreamRx (mid={ingest_mid:?}, ssrc seen={})",
                                ingest_ssrc.is_some()
                            ),
                        }
                    }
                    LegCmd::Shutdown => return Ok(()),
                }
            }
            pkt = async {
                match fanout_rx.as_mut() {
                    Some(rx) => rx.recv().await.ok(),
                    None => std::future::pending().await,
                }
            }, if !is_ingest => {
                if let (Some((pkt, rid)), Some(mid)) = (pkt, egress_mid) {
                    let now = Instant::now();
                    // Layer policy. Runs on EVERY fanned packet, dropped ones included, so
                    // a dry current layer is seen as long as ANY layer flows.
                    policy.on_packet(now, rid, &mut select, |r| {
                        let _ = wiring.kf_tx.send(r);
                    });
                    // Translate the ingest PT to this leg's PT for the same codec
                    // CONFIGURATION (see map_pt on why the format params must match).
                    let ingest_pt = pkt.header.payload_type;
                    let (mapped, is_vp8) = *pt_map.entry(ingest_pt).or_insert_with(|| {
                        let ingest = wiring.ingest_params.lock().unwrap();
                        let egress = pt_space(rtc);
                        let ingest_spec = ingest.iter().find(|(p, _)| *p == ingest_pt).map(|(_, s)| *s);
                        let out = map_pt(&ingest, &egress, ingest_pt);
                        // Once per distinct PT: the mapping decision, codec identity only,
                        // so a silent black screen can never again cost a field test.
                        match (ingest_spec, out) {
                            (Some(s), Some(p)) => {
                                let exact = egress.iter().any(|(ep, es)| *ep == p && es == &s);
                                hollow_log!(
                                    "[HOLLOW-FWD] PT map {ingest_pt:?} -> {p:?} ({:?}/{:?}) {}",
                                    s.codec, s.clock_rate,
                                    if exact { "exact" } else { "FORMAT MISMATCH — may not decode" }
                                );
                            }
                            (Some(s), None) => hollow_log!(
                                "[HOLLOW-FWD] PT {ingest_pt:?} ({:?}) has NO egress mapping — dropping these packets",
                                s.codec
                            ),
                            _ => hollow_log!(
                                "[HOLLOW-FWD] PT {ingest_pt:?} unknown on the ingest leg — dropping"
                            ),
                        }
                        (out, ingest_spec.is_some_and(|s| s.codec == Codec::Vp8))
                    });
                    let Some(egress_pt) = mapped else { continue };
                    // Simulcast layer selection + rewrite. A rid-less source passes through
                    // with ts, payload and the seq's low 16 bits untouched; the seq loses the
                    // ingest's rollovers (see simulcast.rs).
                    let verdict = select.on_packet_at(
                        now,
                        rid,
                        *pkt.header.ssrc,
                        *pkt.seq_no,
                        pkt.header.timestamp,
                        &pkt.payload,
                        is_vp8,
                    );
                    let forwarded = matches!(verdict, Verdict::Forward { .. });
                    policy.on_verdict(now, rid, pkt.header.marker, forwarded, &mut select);
                    let Verdict::Forward { seq, ts, patch } = verdict else { continue };
                    if logged_layer != select.current() {
                        logged_layer = select.current();
                        if let Some(r) = logged_layer {
                            hollow_log!("[HOLLOW-FWD] egress leg serving layer '{r}'");
                        }
                    }
                    let mut api = rtc.direct_api();
                    if let Some(tx) = api.stream_tx_by_mid(mid, None) {
                        // Payload is SFrame ciphertext end to end (a patched VP8 descriptor
                        // rides in the clear BEFORE the encrypted frame). wallclock = arrival
                        // time; nackable(true) means str0m's RTX cache serves egress NACKs.
                        counters
                            .egress_bytes
                            .fetch_add(pkt.payload.len() as u64, Ordering::Relaxed);
                        let mut write = RtpWrite::new(
                            egress_pt,
                            seq.into(),
                            ts,
                            pkt.timestamp,
                            pkt.payload.clone(),
                        )
                        .marker(pkt.header.marker)
                        .nackable(true);
                        if let Some(p) = patch {
                            write = write.vp8_patch(p);
                        }
                        tx.write_rtp(write);
                    } else if !warned_no_tx {
                        warned_no_tx = true;
                        hollow_log!("[HOLLOW-FWD] egress: no StreamTx for negotiated mid — cannot forward");
                    }
                }
            }
            _ = tokio::time::sleep(timeout) => {
                rtc.handle_input(Input::Timeout(Instant::now())).map_err(|e| e.to_string())?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use str0m::format::{Codec, FormatParams};
    use str0m::media::Frequency;

    fn spec(codec: Codec, clock_rate: Frequency, format: FormatParams) -> CodecSpec {
        CodecSpec { codec, clock_rate, channels: None, format }
    }

    fn vp9(profile_id: u32) -> CodecSpec {
        spec(
            Codec::Vp9,
            Frequency::NINETY_KHZ,
            FormatParams { profile_id: Some(profile_id), ..Default::default() },
        )
    }

    fn plain(codec: Codec, clock_rate: Frequency) -> CodecSpec {
        spec(codec, clock_rate, FormatParams::default())
    }

    #[test]
    fn pt_translation_by_codec_and_rate() {
        let ingest = vec![
            (Pt::from(96), plain(Codec::Vp8, Frequency::NINETY_KHZ)),
            (Pt::from(111), plain(Codec::Opus, Frequency::FORTY_EIGHT_KHZ)),
        ];
        let egress = vec![
            (Pt::from(102), plain(Codec::Vp8, Frequency::NINETY_KHZ)),
            (Pt::from(109), plain(Codec::Opus, Frequency::FORTY_EIGHT_KHZ)),
        ];
        assert_eq!(map_pt(&ingest, &egress, Pt::from(96)), Some(Pt::from(102)));
        assert_eq!(map_pt(&ingest, &egress, Pt::from(111)), Some(Pt::from(109)));
        // Unknown ingest PT → None.
        assert_eq!(map_pt(&ingest, &egress, Pt::from(97)), None);
        // Codec absent on egress → None.
        let egress_no_vp8 = vec![(Pt::from(109), plain(Codec::Opus, Frequency::FORTY_EIGHT_KHZ))];
        assert_eq!(map_pt(&ingest, &egress_no_vp8, Pt::from(96)), None);
    }

    /// A codec present MULTIPLE times with different format params must map
    /// profile-for-profile, never to the first entry sharing the codec name.
    #[test]
    fn pt_translation_respects_format_params() {
        let ingest = vec![(Pt::from(98), vp9(0)), (Pt::from(100), vp9(2))];
        // Egress numbers them the other way round AND lists profile 2 first.
        let egress = vec![(Pt::from(45), vp9(2)), (Pt::from(46), vp9(0))];
        assert_eq!(
            map_pt(&ingest, &egress, Pt::from(98)),
            Some(Pt::from(46)),
            "profile-0 VP9 must map to the egress profile-0 entry"
        );
        assert_eq!(
            map_pt(&ingest, &egress, Pt::from(100)),
            Some(Pt::from(45)),
            "profile-2 VP9 must map to the egress profile-2 entry"
        );
    }

    /// No exact format match → fall back to codec+clock rate rather than
    /// dropping the stream (the caller logs the mismatch).
    #[test]
    fn pt_translation_falls_back_when_format_absent() {
        let ingest = vec![(Pt::from(98), vp9(0))];
        let egress = vec![(Pt::from(120), vp9(2))];
        assert_eq!(map_pt(&ingest, &egress, Pt::from(98)), Some(Pt::from(120)));
    }
    /// HOL-SEC-237: a client strips every non-public candidate from the SDP it sends
    /// the relay's forwarder. The leg must still form: the forwarder learns the
    /// client's NAT address from the client's own checks (peer reflexive), as it does
    /// for every client behind a NAT.
    #[test]
    fn a_forwarder_leg_forms_without_any_lan_candidate_of_the_client() {
        use str0m::net::{Protocol, Receive};
        let lan: SocketAddr = "192.168.1.20:50000".parse().unwrap();
        let nat: SocketAddr = "203.0.113.7:61000".parse().unwrap();
        let fwd: SocketAddr = "198.51.100.10:40000".parse().unwrap();
        let t0 = Instant::now();
        let mut client = Rtc::builder().build(t0);
        client.add_local_candidate(Candidate::host(lan, "udp").unwrap());
        let mut box_rtc = Rtc::builder().set_rtp_mode(true).build(t0);
        box_rtc.add_local_candidate(Candidate::host(fwd, "udp").unwrap());

        let mut api = client.sdp_api();
        api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let sent = crate::node::ice_privacy::strip_private_hosts(&offer.to_sdp_string());
        assert!(!sent.contains("192.168.1.20"), "{sent}");
        let answer = box_rtc.sdp_api().accept_offer(SdpOffer::from_sdp_string(&sent).unwrap()).unwrap();
        client.sdp_api().accept_answer(pending, answer).unwrap();

        // Only the NAT's address reaches the box; it answers there and the NAT maps back.
        let mut now = t0;
        let mut connected = (false, false);
        for _ in 0..4000 {
            let mut wire: Vec<(bool, Vec<u8>)> = Vec::new();
            for (is_client, rtc) in [(true, &mut client), (false, &mut box_rtc)] {
                loop {
                    match rtc.poll_output().unwrap() {
                        Output::Timeout(_) => break,
                        Output::Transmit(t) => wire.push((is_client, t.contents.to_vec())),
                        Output::Event(Event::Connected) => {
                            if is_client { connected.0 = true } else { connected.1 = true }
                        }
                        Output::Event(_) => {}
                    }
                }
            }
            if connected == (true, true) {
                return;
            }
            for (from_client, bytes) in wire {
                let (rtc, source, destination) =
                    if from_client { (&mut box_rtc, nat, fwd) } else { (&mut client, fwd, lan) };
                let input = Receive::new(Protocol::Udp, source, destination, &bytes).unwrap();
                rtc.handle_input(Input::Receive(now, input)).unwrap();
            }
            now += Duration::from_millis(5);
            client.handle_input(Input::Timeout(now)).unwrap();
            box_rtc.handle_input(Input::Timeout(now)).unwrap();
        }
        panic!("the leg never formed: client {}, forwarder {}", connected.0, connected.1);
    }


    /// One str0m end of a loopback test (the sharer or the viewer), stepped by hand.
    struct LoopPeer {
        rtc: Rtc,
        sock: UdpSocket,
        addr: SocketAddr,
        connected: bool,
        rtp_in: usize,
        /// The last payload byte of the newest packet: tests tag each layer with it.
        last_tag: Option<u8>,
        /// The media the peer took, from its MediaAdded event.
        mid: Option<Mid>,
        keyframe_asks: usize,
    }

    impl LoopPeer {
        async fn new() -> Self {
            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let addr = sock.local_addr().unwrap();
            let mut rtc = Rtc::builder().set_rtp_mode(true).build(Instant::now());
            rtc.add_local_candidate(Candidate::host(addr, "udp").unwrap());
            Self { rtc, sock, addr, connected: false, rtp_in: 0, last_tag: None, mid: None, keyframe_asks: 0 }
        }

        async fn step(&mut self) {
            loop {
                match self.rtc.poll_output().unwrap() {
                    Output::Transmit(t) => {
                        let _ = self.sock.send_to(&t.contents, t.destination).await;
                    }
                    Output::Timeout(_) => break,
                    Output::Event(Event::Connected) => self.connected = true,
                    Output::Event(Event::MediaAdded(m)) => self.mid = Some(m.mid),
                    Output::Event(Event::KeyframeRequest(_)) => self.keyframe_asks += 1,
                    Output::Event(Event::RtpPacket(p)) => {
                        self.rtp_in += 1;
                        self.last_tag = p.payload.last().copied();
                    }
                    Output::Event(_) => {}
                }
            }
            let mut buf = [0u8; 2000];
            while let Ok((n, from)) = self.sock.try_recv_from(&mut buf) {
                let r = str0m::net::Receive::new(str0m::net::Protocol::Udp, from, self.addr, &buf[..n])
                    .unwrap();
                self.rtc.handle_input(Input::Receive(Instant::now(), r)).unwrap();
            }
            self.rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
        }
    }

    async fn leg_socket() -> (UdpSocket, Advertise) {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let host = sock.local_addr().unwrap();
        (sock, Advertise { host, stun: None })
    }

    /// #202 through the real pumps: a share runs long enough for its 16-bit seq to
    /// wrap at the forwarder's ingest, then a viewer attaches. Its egress leg must
    /// still authenticate at the viewer, whose SRTP starts at rollover 0 (libwebrtc
    /// logged `Failed to unprotect SRTP packet, err=7` on every packet, a black share).
    #[tokio::test]
    async fn a_viewer_attaching_after_the_share_wrapped_decrypts_its_leg() {
        let (fanout_tx, _) = tokio::sync::broadcast::channel::<super::super::stream::FanPkt>(512);
        let (kf_tx, _kf_rx) = mpsc::unbounded_channel();
        let wiring = Arc::new(StreamWiring {
            fanout_tx,
            kf_tx,
            ingest_params: std::sync::Mutex::new(Vec::new()),
        });
        let counters = Arc::new(StreamCounters::default());
        let key = (String::new(), String::new(), String::new());
        let (ended_tx, _ended_rx) = mpsc::unbounded_channel();

        // Sharer -> ingest leg.
        let (in_sock, in_adv) = leg_socket().await;
        let (in_cmd, in_rx) = mpsc::unbounded_channel();
        tokio::spawn(run_ingest_leg(
            in_sock, in_adv, in_rx, wiring.clone(), counters.clone(),
            Arc::new(AtomicBool::new(false)),
            LegEnded { stream: key.clone(), viewer: None }, ended_tx.clone(),
        ));
        let mut sharer = LoopPeer::new().await;
        let mut api = sharer.rtc.sdp_api();
        let mid = api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let (tx, rx) = oneshot::channel();
        in_cmd.send(LegCmd::AcceptOffer(offer.to_sdp_string(), tx)).unwrap();
        let answer = SdpAnswer::from_sdp_string(&rx.await.unwrap().unwrap()).unwrap();
        sharer.rtc.sdp_api().accept_answer(pending, answer).unwrap();
        let pt = sharer
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|p| p.spec().codec == Codec::Vp8)
            .map(|p| p.pt())
            .unwrap();

        let mut next_seq: u64 = 65_000;
        let send = |sharer: &mut LoopPeer, next_seq: &mut u64, n: u64| {
            let mut api = sharer.rtc.direct_api();
            let tx = api.stream_tx_by_mid(mid, None).expect("sharer StreamTx");
            for _ in 0..n {
                let payload: Arc<[u8]> = Arc::from(vec![0x90u8, 0, 1, 2, 3, 4, 5, 6].as_slice());
                tx.write_rtp(
                    RtpWrite::new(pt, (*next_seq).into(), (*next_seq as u32) * 3000, Instant::now(), payload)
                        .nackable(true),
                );
                *next_seq += 1;
            }
        };

        let deadline = Instant::now() + Duration::from_secs(20);
        while !sharer.connected {
            assert!(Instant::now() < deadline, "the ingest leg never connected");
            sharer.step().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // Past the 16-bit wrap at the ingest (65_000 + 1_000 > 65_535).
        while next_seq < 66_000 {
            assert!(Instant::now() < deadline, "the ingest never took the share");
            send(&mut sharer, &mut next_seq, 20);
            sharer.step().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        while counters.ingest_pkts.load(Ordering::Relaxed) < 900 {
            assert!(Instant::now() < deadline, "the ingest decrypted too little to test");
            sharer.step().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        // Only now does the viewer attach.
        let (out_sock, out_adv) = leg_socket().await;
        let (out_cmd, out_rx) = mpsc::unbounded_channel();
        let (offer_tx, offer_rx) = oneshot::channel();
        tokio::spawn(run_egress_leg(
            out_sock, out_adv, out_rx, wiring.clone(), counters.clone(),
            Arc::new(AtomicBool::new(false)), false, offer_tx,
            LegEnded { stream: key, viewer: Some("viewer".into()) }, ended_tx,
        ));
        let mut viewer = LoopPeer::new().await;
        let offer = SdpOffer::from_sdp_string(&offer_rx.await.unwrap().unwrap()).unwrap();
        let answer = viewer.rtc.sdp_api().accept_offer(offer).unwrap();
        out_cmd.send(LegCmd::AcceptAnswer(answer.to_sdp_string())).unwrap();

        let mut sent_after_connect = 0u64;
        while viewer.rtp_in < 100 {
            assert!(
                Instant::now() < deadline,
                "the viewer authenticated {} packet(s) of {sent_after_connect} sent after it connected",
                viewer.rtp_in
            );
            send(&mut sharer, &mut next_seq, 4);
            if viewer.connected {
                sent_after_connect += 4;
            }
            sharer.step().await;
            viewer.step().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// A leg that attaches while the share already flows must still send its own ICE
    /// checks: behind a NAT nothing reaches it before they do.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_leg_attached_to_a_busy_stream_sends_its_checks() {
        let (fanout_tx, mut seen) = tokio::sync::broadcast::channel::<super::super::stream::FanPkt>(512);
        let (kf_tx, _kf_rx) = mpsc::unbounded_channel();
        let wiring = Arc::new(StreamWiring {
            fanout_tx: fanout_tx.clone(),
            kf_tx,
            ingest_params: std::sync::Mutex::new(Vec::new()),
        });
        // One real packet of a share, repeated below.
        let (in_ended, _in_ended_rx) = mpsc::unbounded_channel();
        let (in_sock, in_adv) = leg_socket().await;
        let (in_cmd, in_rx) = mpsc::unbounded_channel();
        tokio::spawn(run_ingest_leg(
            in_sock, in_adv, in_rx, wiring.clone(), Arc::new(StreamCounters::default()),
            Arc::new(AtomicBool::new(false)),
            LegEnded { stream: Default::default(), viewer: None }, in_ended,
        ));
        let mut sharer = LoopPeer::new().await;
        let mut api = sharer.rtc.sdp_api();
        let mid = api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let (tx, rx) = oneshot::channel();
        in_cmd.send(LegCmd::AcceptOffer(offer.to_sdp_string(), tx)).unwrap();
        let answer = SdpAnswer::from_sdp_string(&rx.await.unwrap().unwrap()).unwrap();
        sharer.rtc.sdp_api().accept_answer(pending, answer).unwrap();
        let pt = sharer.rtc.codec_config().params().iter()
            .find(|p| p.spec().codec == Codec::Vp8).map(|p| p.pt()).unwrap();
        let t0 = Instant::now();
        let mut seq = 1u64;
        let pkt = loop {
            assert!(t0.elapsed() < Duration::from_secs(20), "the ingest never took a packet");
            if sharer.connected {
                let payload: Arc<[u8]> = Arc::from([0x90u8, 0, 1, 2].as_slice());
                sharer.rtc.direct_api().stream_tx_by_mid(mid, None).unwrap().write_rtp(
                    RtpWrite::new(pt, seq.into(), seq as u32 * 3000, Instant::now(), payload));
                seq += 1;
            }
            sharer.step().await;
            if let Ok(p) = seen.try_recv() {
                break p;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        };

        let stop = Arc::new(AtomicBool::new(false));
        let flood = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    // Without a pause: a packet is always there before a timer can end,
                    // as in a burst of video, whatever the machine's load.
                    let _ = fanout_tx.send(pkt.clone());
                }
            })
        };

        let (ended_tx, _ended_rx) = mpsc::unbounded_channel();
        let (sock, adv) = leg_socket().await;
        let (cmd, rx) = mpsc::unbounded_channel();
        let (offer_tx, offer_rx) = oneshot::channel();
        let up = Arc::new(AtomicBool::new(false));
        tokio::spawn(run_egress_leg(
            sock, adv, rx, wiring, Arc::new(StreamCounters::default()), up.clone(), false, offer_tx,
            LegEnded { stream: Default::default(), viewer: Some("far".into()) }, ended_tx,
        ));
        let mut far = LoopPeer::new().await;
        let offer = SdpOffer::from_sdp_string(&offer_rx.await.unwrap().unwrap()).unwrap();
        let answer = far.rtc.sdp_api().accept_offer(offer).unwrap();
        cmd.send(LegCmd::AcceptAnswer(answer.to_sdp_string())).unwrap();

        // The far end's checks die at our NAT until we have sent one ourselves.
        let mut first = [0u8; 1];
        let heard = tokio::time::timeout(Duration::from_secs(3), far.sock.peek_from(&mut first)).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while heard.is_ok() && !up.load(Ordering::Relaxed) && Instant::now() < deadline {
            far.step().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        stop.store(true, Ordering::Relaxed);
        flood.join().unwrap();
        assert!(heard.is_ok(), "the leg never sent a check while the share flowed");
        assert!(up.load(Ordering::Relaxed), "the leg never connected while the share flowed");
    }

    /// m1-fps: libwebrtc pauses the full simulcast layer outright when its bandwidth
    /// estimate dips, while the low layer keeps encoding the same frames. A viewer on
    /// the full layer must reach the low layer within a fraction of a second: the leg
    /// waited 2.5 s before even asking, a ~2.8 s freeze at every dip.
    #[tokio::test]
    async fn a_paused_full_layer_moves_its_viewer_to_the_low_layer_at_once() {
        const F_TAG: u8 = 0xF1;
        const Q_TAG: u8 = 0x51;
        let (fanout_tx, _) = tokio::sync::broadcast::channel::<super::super::stream::FanPkt>(512);
        let (kf_tx, mut kf_rx) = mpsc::unbounded_channel();
        let wiring = Arc::new(StreamWiring {
            fanout_tx,
            kf_tx,
            ingest_params: std::sync::Mutex::new(Vec::new()),
        });
        let counters = Arc::new(StreamCounters::default());
        let key = (String::new(), String::new(), String::new());
        let (ended_tx, _ended_rx) = mpsc::unbounded_channel();

        let (in_sock, in_adv) = leg_socket().await;
        let (in_cmd, in_rx) = mpsc::unbounded_channel();
        tokio::spawn(run_ingest_leg(
            in_sock, in_adv, in_rx, wiring.clone(), counters.clone(),
            Arc::new(AtomicBool::new(false)),
            LegEnded { stream: key.clone(), viewer: None }, ended_tx.clone(),
        ));
        let mut sharer = LoopPeer::new().await;
        let mut sim = str0m::media::Simulcast::new();
        sim.add_send_layer(str0m::media::SimulcastLayer::new(RID_LOW));
        sim.add_send_layer(str0m::media::SimulcastLayer::new(RID_FULL));
        let mut api = sharer.rtc.sdp_api();
        let mid = api.add_media(MediaKind::Video, Direction::SendOnly, None, None, Some(sim));
        let (offer, pending) = api.apply().unwrap();
        let (tx, rx) = oneshot::channel();
        in_cmd.send(LegCmd::AcceptOffer(offer.to_sdp_string(), tx)).unwrap();
        let answer = SdpAnswer::from_sdp_string(&rx.await.unwrap().unwrap()).unwrap();
        sharer.rtc.sdp_api().accept_answer(pending, answer).unwrap();
        let pt = sharer
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|p| p.spec().codec == Codec::Vp8)
            .map(|p| p.pt())
            .unwrap();

        // One single-packet frame per layer per 60 fps tick. A frame is a keyframe when
        // it is a layer's first or the forwarder asked for one KEY_DELAY ago (the PLI's
        // round trip and the encoder), long enough that a leg wavering while it waits
        // shows.
        struct Layer {
            rid: Rid,
            tag: u8,
            seq: u64,
            pid: u16,
            key_due: bool,
        }
        let mut f = Layer { rid: Rid::from(RID_FULL), tag: F_TAG, seq: 1, pid: 1, key_due: true };
        let mut q = Layer { rid: Rid::from(RID_LOW), tag: Q_TAG, seq: 1, pid: 1, key_due: true };
        let mut tick: u32 = 0;
        const KEY_DELAY: Duration = Duration::from_millis(400);
        let mut asked: Vec<(Instant, Option<Rid>)> = Vec::new();
        let send = |sharer: &mut LoopPeer, l: &mut Layer, tick: u32| {
            let mut api = sharer.rtc.direct_api();
            let tx = api.stream_tx_by_mid(mid, Some(l.rid)).expect("layer StreamTx");
            let p = if l.key_due { 0x00 } else { 0x01 };
            let payload: Arc<[u8]> = Arc::from(
                vec![0x90u8, 0x80, 0x80 | (l.pid >> 8) as u8, l.pid as u8, p, 0xAA, l.tag].as_slice(),
            );
            tx.write_rtp(
                RtpWrite::new(pt, l.seq.into(), tick * 1500, Instant::now(), payload)
                    .marker(true)
                    .nackable(true),
            );
            l.seq += 1;
            l.pid = (l.pid + 1) & 0x7FFF;
            l.key_due = false;
        };

        let deadline = Instant::now() + Duration::from_secs(30);
        while !sharer.connected {
            assert!(Instant::now() < deadline, "the ingest leg never connected");
            sharer.step().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        let (out_sock, out_adv) = leg_socket().await;
        let (out_cmd, out_rx) = mpsc::unbounded_channel();
        let (offer_tx, offer_rx) = oneshot::channel();
        tokio::spawn(run_egress_leg(
            out_sock, out_adv, out_rx, wiring.clone(), counters.clone(),
            Arc::new(AtomicBool::new(false)), false, offer_tx,
            LegEnded { stream: key, viewer: Some("viewer".into()) }, ended_tx,
        ));
        let mut viewer = LoopPeer::new().await;
        let offer = SdpOffer::from_sdp_string(&offer_rx.await.unwrap().unwrap()).unwrap();
        let answer = viewer.rtc.sdp_api().accept_offer(offer).unwrap();
        out_cmd.send(LegCmd::AcceptAnswer(answer.to_sdp_string())).unwrap();

        // Both layers run until the viewer has watched the full layer for a while.
        let mut f_running = true;
        let mut stopped_at: Option<Instant> = None;
        let mut viewer_asked = false;
        let mut next_tick = Instant::now();
        loop {
            assert!(Instant::now() < deadline, "the viewer never settled (tag {:?})", viewer.last_tag);
            if Instant::now() >= next_tick {
                next_tick += Duration::from_micros(16_667);
                tick += 1;
                while let Ok(r) = kf_rx.try_recv() {
                    if stopped_at.is_some() && r == Some(f.rid) {
                        panic!("the leg went back to the paused layer while its new one was coming");
                    }
                    asked.push((Instant::now(), r));
                }
                let due: Vec<Option<Rid>> = asked
                    .iter()
                    .filter(|(t, _)| t.elapsed() >= KEY_DELAY)
                    .map(|(_, r)| *r)
                    .collect();
                asked.retain(|(t, _)| t.elapsed() < KEY_DELAY);
                for r in due {
                    match r {
                        Some(r) if r == f.rid => f.key_due = true,
                        Some(r) if r == q.rid => q.key_due = true,
                        _ => {
                            f.key_due = true;
                            q.key_due = true;
                        }
                    }
                }
                send(&mut sharer, &mut q, tick);
                if f_running {
                    send(&mut sharer, &mut f, tick);
                }
            }
            sharer.step().await;
            viewer.step().await;
            // Past the climb-back gate (5 s): a leg that just fell off a long-flowing
            // full layer must not climb straight back onto it.
            if f_running && viewer.rtp_in >= 400 && viewer.last_tag == Some(F_TAG) {
                // libwebrtc pauses the full layer: nothing more of it.
                f_running = false;
                stopped_at = Some(Instant::now());
            }
            // The viewer's own PLI mid-switch (its picture stalled): it must hurry the
            // layer the leg is moving to, never the paused one.
            if let Some(t) = stopped_at
                && !viewer_asked
                && t.elapsed() >= Duration::from_millis(550)
                && viewer.last_tag == Some(F_TAG)
            {
                viewer_asked = true;
                let mid = viewer.mid.expect("the viewer took the media");
                let mut api = viewer.rtc.direct_api();
                if let Some(rx) = api.stream_rx_by_mid(mid, None) {
                    rx.request_keyframe(str0m::media::KeyframeRequestKind::Pli);
                }
            }
            if let Some(t) = stopped_at
                && viewer.last_tag == Some(Q_TAG)
            {
                let took = t.elapsed();
                assert!(
                    took < Duration::from_millis(1100),
                    "the viewer saw nothing for {took:?} after the full layer paused"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    // A two-layer sharer and one viewer, shared by the tests below.
    struct RLayer {
        rid: Rid,
        tag: u8,
        seq: u64,
        pid: u16,
        key_due: bool,
        on: bool,
    }

    struct Rig {
        sharer: LoopPeer,
        viewer: LoopPeer,
        mid: Mid,
        pt: Pt,
        f: RLayer,
        q: RLayer,
        kf_rx: mpsc::UnboundedReceiver<Option<Rid>>,
        asked: Vec<(Instant, Option<Rid>)>,
        tick: u32,
        next_tick: Instant,
        _keep: (
            mpsc::UnboundedSender<LegCmd>,
            mpsc::UnboundedSender<LegCmd>,
            mpsc::UnboundedReceiver<LegEnded>,
        ),
    }

    const RF_TAG: u8 = 0xF1;
    const RQ_TAG: u8 = 0x51;

    impl Rig {
        async fn new() -> Self {
            let (fanout_tx, _) = tokio::sync::broadcast::channel::<super::super::stream::FanPkt>(512);
            let (kf_tx, kf_rx) = mpsc::unbounded_channel();
            let wiring = Arc::new(StreamWiring { fanout_tx, kf_tx, ingest_params: std::sync::Mutex::new(Vec::new()) });
            let counters = Arc::new(StreamCounters::default());
            let key = (String::new(), String::new(), String::new());
            let (ended_tx, ended_rx) = mpsc::unbounded_channel();
            let (in_sock, in_adv) = leg_socket().await;
            let (in_cmd, in_rx) = mpsc::unbounded_channel();
            tokio::spawn(run_ingest_leg(
                in_sock, in_adv, in_rx, wiring.clone(), counters.clone(),
                Arc::new(AtomicBool::new(false)),
                LegEnded { stream: key.clone(), viewer: None }, ended_tx.clone(),
            ));
            let mut sharer = LoopPeer::new().await;
            let mut sim = str0m::media::Simulcast::new();
            sim.add_send_layer(str0m::media::SimulcastLayer::new(RID_LOW));
            sim.add_send_layer(str0m::media::SimulcastLayer::new(RID_FULL));
            let mut api = sharer.rtc.sdp_api();
            let mid = api.add_media(MediaKind::Video, Direction::SendOnly, None, None, Some(sim));
            let (offer, pending) = api.apply().unwrap();
            let (tx, rx) = oneshot::channel();
            in_cmd.send(LegCmd::AcceptOffer(offer.to_sdp_string(), tx)).unwrap();
            let answer = SdpAnswer::from_sdp_string(&rx.await.unwrap().unwrap()).unwrap();
            sharer.rtc.sdp_api().accept_answer(pending, answer).unwrap();
            let pt = sharer.rtc.codec_config().params().iter()
                .find(|p| p.spec().codec == Codec::Vp8).map(|p| p.pt()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !sharer.connected {
                assert!(Instant::now() < deadline, "the ingest leg never connected");
                sharer.step().await;
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let (out_sock, out_adv) = leg_socket().await;
            let (out_cmd, out_rx) = mpsc::unbounded_channel();
            let (offer_tx, offer_rx) = oneshot::channel();
            tokio::spawn(run_egress_leg(
                out_sock, out_adv, out_rx, wiring.clone(), counters.clone(),
                Arc::new(AtomicBool::new(false)), false, offer_tx,
                LegEnded { stream: key, viewer: Some("viewer".into()) }, ended_tx,
            ));
            let mut viewer = LoopPeer::new().await;
            let offer = SdpOffer::from_sdp_string(&offer_rx.await.unwrap().unwrap()).unwrap();
            let answer = viewer.rtc.sdp_api().accept_offer(offer).unwrap();
            out_cmd.send(LegCmd::AcceptAnswer(answer.to_sdp_string())).unwrap();
            Self {
                sharer, viewer, mid, pt,
                f: RLayer { rid: Rid::from(RID_FULL), tag: RF_TAG, seq: 1, pid: 1, key_due: true, on: true },
                q: RLayer { rid: Rid::from(RID_LOW), tag: RQ_TAG, seq: 1, pid: 1, key_due: true, on: true },
                kf_rx, asked: Vec::new(), tick: 0, next_tick: Instant::now(),
                _keep: (in_cmd, out_cmd, ended_rx),
            }
        }

        fn send(sharer: &mut LoopPeer, mid: Mid, pt: Pt, l: &mut RLayer, tick: u32) {
            let mut api = sharer.rtc.direct_api();
            let tx = api.stream_tx_by_mid(mid, Some(l.rid)).expect("layer StreamTx");
            let p = if l.key_due { 0x00 } else { 0x01 };
            let payload: Arc<[u8]> = Arc::from(
                vec![0x90u8, 0x80, 0x80 | (l.pid >> 8) as u8, l.pid as u8, p, 0xAA, l.tag].as_slice(),
            );
            tx.write_rtp(RtpWrite::new(pt, l.seq.into(), tick * 1500, Instant::now(), payload).marker(true).nackable(true));
            l.seq += 1;
            l.pid = (l.pid + 1) & 0x7FFF;
            l.key_due = false;
        }

        /// One pass: on a 60 fps tick each running layer sends one frame, q FIRST; a
        /// keyframe ask is answered 150 ms later, and only by a layer that is running
        /// (libwebrtc ignores a keyframe ask for a paused layer). Returns the asks seen.
        async fn pass(&mut self) -> Vec<Option<Rid>> {
            let mut seen = Vec::new();
            if Instant::now() >= self.next_tick {
                self.next_tick += Duration::from_micros(16_667);
                self.tick += 1;
                while let Ok(r) = self.kf_rx.try_recv() {
                    seen.push(r);
                    self.asked.push((Instant::now(), r));
                }
                let due: Vec<Option<Rid>> = self.asked.iter()
                    .filter(|(t, _)| t.elapsed() >= Duration::from_millis(150)).map(|(_, r)| *r).collect();
                self.asked.retain(|(t, _)| t.elapsed() < Duration::from_millis(150));
                for r in due {
                    let (fr, qr) = (self.f.rid, self.q.rid);
                    if (r.is_none() || r == Some(fr)) && self.f.on { self.f.key_due = true; }
                    if (r.is_none() || r == Some(qr)) && self.q.on { self.q.key_due = true; }
                }
                let tick = self.tick;
                if self.q.on { Self::send(&mut self.sharer, self.mid, self.pt, &mut self.q, tick); }
                if self.f.on { Self::send(&mut self.sharer, self.mid, self.pt, &mut self.f, tick); }
            }
            self.sharer.step().await;
            self.viewer.step().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
            seen
        }

        async fn until(&mut self, what: &str, limit: Duration, mut done: impl FnMut(&Rig, &[Option<Rid>]) -> bool) {
            let end = Instant::now() + limit;
            loop {
                assert!(Instant::now() < end, "{what}: never (viewer tag {:?})", self.viewer.last_tag);
                let seen = self.pass().await;
                if done(self, &seen) {
                    return;
                }
            }
        }

        async fn run_for(&mut self, d: Duration) -> Vec<Option<Rid>> {
            let end = Instant::now() + d;
            let mut all = Vec::new();
            while Instant::now() < end {
                all.extend(self.pass().await);
            }
            all
        }
    }

    /// A keyframe ask is sent while its asker waits and skipped once it gave up.
    #[tokio::test]
    async fn an_ask_its_asker_gave_up_on_never_goes_upstream() {
        let mut r = Rig::new().await;
        r.until("the viewer sees the share", Duration::from_secs(30), |r, _| r.viewer.rtp_in > 20).await;
        r.run_for(Duration::from_millis(300)).await;
        let before = r.sharer.keyframe_asks;
        for _ in 0..5 {
            let (sent, _) = oneshot::channel();
            r._keep.0.send(LegCmd::RequestKeyframe(None, sent)).ok().unwrap();
        }
        r.run_for(Duration::from_millis(500)).await;
        assert_eq!(r.sharer.keyframe_asks, before, "a leg that wakes up sends its backlog");
        let (sent, mut was_sent) = oneshot::channel();
        r._keep.0.send(LegCmd::RequestKeyframe(None, sent)).ok().unwrap();
        r.until("the ask reaches the sharer", Duration::from_secs(5), |r, _| r.sharer.keyframe_asks > before).await;
        assert_eq!(was_sent.try_recv(), Ok(true));
    }

    /// A phone sends NOTHING while its screen is still. Both layers quiet
    /// for 3 s, then the screen changes and the low layer's frame lands first: the
    /// full layer never paused, so a viewer on it must stay there.
    #[tokio::test]
    async fn a_still_screen_on_both_layers_keeps_the_viewer_on_the_full_layer() {
        let mut r = Rig::new().await;
        r.until("viewer on the full layer", Duration::from_secs(30), |r, _| {
            r.viewer.rtp_in >= 120 && r.viewer.last_tag == Some(RF_TAG)
        }).await;
        r.f.on = false;
        r.q.on = false;
        r.run_for(Duration::from_secs(3)).await;
        // The low layer's encoder finishes first (Android's SimulcastEncoderAdapter
        // runs one encoder per layer): its frame lands a frame time before f's.
        r.q.on = true;
        let mut asks = r.run_for(Duration::from_millis(20)).await;
        r.f.on = true;
        asks.extend(r.run_for(Duration::from_millis(1500)).await);
        let low = Some(Rid::from(RID_LOW));
        assert!(!asks.contains(&low), "the leg left the full layer after a still screen: asks {asks:?}");
        assert_eq!(r.viewer.last_tag, Some(RF_TAG), "the viewer was moved to the low layer");
    }

    /// The leg is climbing back to f and f pauses again before its keyframe.
    /// The leg keeps forwarding q (current); the viewer's PLI must reach a layer that
    /// can answer it (q or every layer), not only the paused f.
    #[tokio::test]
    async fn a_viewer_pli_while_the_climb_back_target_paused_reaches_a_running_layer() {
        let mut r = Rig::new().await;
        let full = Some(Rid::from(RID_FULL));
        let low = Some(Rid::from(RID_LOW));
        r.until("viewer on the full layer", Duration::from_secs(30), |r, _| {
            r.viewer.rtp_in >= 120 && r.viewer.last_tag == Some(RF_TAG)
        }).await;
        r.f.on = false;
        r.until("fallback to q", Duration::from_secs(5), |r, _| r.viewer.last_tag == Some(RQ_TAG)).await;
        r.f.on = true;
        // Climb-back: the leg asks f for a keyframe; f pauses again before answering.
        r.until("climb-back ask", Duration::from_secs(20), |_, seen| seen.contains(&full)).await;
        r.f.on = false;
        r.asked.clear();
        r.run_for(Duration::from_millis(300)).await;
        assert_eq!(r.viewer.last_tag, Some(RQ_TAG), "the leg still serves q");
        let mid = r.viewer.mid.expect("the viewer took the media");
        {
            let mut api = r.viewer.rtc.direct_api();
            api.stream_rx_by_mid(mid, None).expect("viewer StreamRx")
                .request_keyframe(str0m::media::KeyframeRequestKind::Pli);
        }
        let asks = r.run_for(Duration::from_millis(2500)).await;
        assert!(
            asks.iter().any(|a| *a == low || a.is_none()),
            "the viewer's PLI never reached the layer it is watching: asks {asks:?}"
        );
    }
}
