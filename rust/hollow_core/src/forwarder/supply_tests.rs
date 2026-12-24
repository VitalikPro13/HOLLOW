//! One real engine on loopback sockets, supplied by the sharers themselves, as every
//! client does since 0.15.3 (HOL-SEC-322).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, Mid, Simulcast, SimulcastLayer};
use str0m::rtp::RtpWrite;
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::engine::{self, EngineCmd, OutSignal};
use super::simulcast::{RID_FULL, RID_LOW};
use super::ForwarderConfig;
use crate::node::types::{MessageEnvelope, StreamOrigin};

const ANN: &str = "ann";
const BOB: &str = "bob";

fn origin(owner: &str) -> Box<StreamOrigin> {
    Box::new(StreamOrigin { peer: owner.into(), kind: "screen".into(), stream: "s1".into() })
}

/// A client's end of a leg, stepped by hand.
struct End {
    rtc: Rtc,
    sock: UdpSocket,
    addr: SocketAddr,
    connected: bool,
    rtp_in: usize,
    /// The last payload byte of the newest packet: each sharer tags its own.
    last_tag: u8,
    seq: u64,
    keyframe_asks: usize,
    /// Packets that start a VP8 keyframe.
    keyframes: usize,
}

impl End {
    async fn new() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let mut rtc = Rtc::builder().set_rtp_mode(true).build(Instant::now());
        rtc.add_local_candidate(Candidate::host(addr, "udp").unwrap());
        Self { rtc, sock, addr, connected: false, rtp_in: 0, last_tag: 0, seq: 1, keyframe_asks: 0, keyframes: 0 }
    }

    /// The two-layer offer the app sends every forwarder that selects layers.
    fn offer(&mut self) -> (String, SdpPendingOffer, Mid) {
        let mut sim = Simulcast::new();
        sim.add_send_layer(SimulcastLayer::new(RID_LOW));
        sim.add_send_layer(SimulcastLayer::new(RID_FULL));
        let mut api = self.rtc.sdp_api();
        let mid = api.add_media(MediaKind::Video, Direction::SendOnly, None, None, Some(sim));
        let (offer, pending) = api.apply().unwrap();
        (offer.to_sdp_string(), pending, mid)
    }

    /// One keyframe packet on the full layer.
    fn send_frame(&mut self, mid: Mid, tag: u8) {
        self.send_packet(mid, tag, true);
    }

    fn send_packet(&mut self, mid: Mid, tag: u8, key: bool) {
        let pt = self.rtc.codec_config().params().iter()
            .find(|p| p.spec().codec == Codec::Vp8).map(|p| p.pt()).unwrap();
        let seq = self.seq;
        self.seq += 1;
        if let Some(tx) = self.rtc.direct_api().stream_tx_by_mid(mid, Some(RID_FULL.into())) {
            let payload: Arc<[u8]> =
                Arc::from([0x90u8, 0x80, 0x80 | (seq >> 8) as u8 & 0x7f, seq as u8, !key as u8, 0xAA, tag].as_slice());
            tx.write_rtp(
                RtpWrite::new(pt, seq.into(), seq as u32 * 3000, Instant::now(), payload).marker(true).nackable(true),
            );
        }
    }

    async fn step(&mut self) {
        loop {
            match self.rtc.poll_output().unwrap() {
                Output::Transmit(t) => { let _ = self.sock.send_to(&t.contents, t.destination).await; }
                Output::Timeout(_) => break,
                Output::Event(Event::Connected) => self.connected = true,
                Output::Event(Event::KeyframeRequest(_)) => self.keyframe_asks += 1,
                Output::Event(Event::RtpPacket(p)) => {
                    self.keyframes += (p.payload.get(4) == Some(&0)) as usize;
                    self.rtp_in += 1;
                    self.last_tag = p.payload.last().copied().unwrap_or(0);
                }
                Output::Event(_) => {}
            }
        }
        let mut buf = [0u8; 2000];
        while let Ok((n, from)) = self.sock.try_recv_from(&mut buf) {
            let r = str0m::net::Receive::new(str0m::net::Protocol::Udp, from, self.addr, &buf[..n]).unwrap();
            self.rtc.handle_input(Input::Receive(Instant::now(), r)).unwrap();
        }
        self.rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
    }
}

struct Sharer {
    name: &'static str,
    tag: u8,
    end: End,
    mid: Mid,
    pending: Option<SdpPendingOffer>,
}

struct Watch {
    viewer: &'static str,
    of: &'static str,
    end: End,
}

/// One forwarder, whoever shares through it and whoever watches.
struct Room {
    tx: mpsc::UnboundedSender<EngineCmd>,
    out: mpsc::UnboundedReceiver<OutSignal>,
    sharers: Vec<Sharer>,
    watches: Vec<Watch>,
}

impl Room {
    fn new() -> Self {
        let cfg = Arc::new(ForwarderConfig {
            relay_domain: String::new(),
            license_key: None,
            data_dir: String::new(),
            public_ip: "127.0.0.1".into(),
            stun_server: None,
            udp_port_min: 0,
            udp_port_max: 0,
            max_streams_global: 4,
            max_streams_per_sender: 2,
            max_legs_per_stream: 4,
            max_egress_bps: 0,
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let (out_tx, out) = mpsc::unbounded_channel();
        tokio::spawn(engine::run(cfg, rx, out_tx));
        Self { tx, out, sharers: Vec::new(), watches: Vec::new() }
    }

    fn signal(&self, sender: &str, envelope: MessageEnvelope) {
        self.tx.send(EngineCmd::Signal { sender: sender.into(), envelope }).ok().unwrap();
    }

    async fn share(&mut self, name: &'static str, tag: u8, viewers: &[&str]) {
        self.signal(name, MessageEnvelope::FwdStreamRegister {
            origin: origin(name),
            allowed_viewers: viewers.iter().map(|s| s.to_string()).collect(),
            low_viewers: Vec::new(),
            feeder: String::new(),
        });
        let mut end = End::new().await;
        let (sdp, pending, mid) = end.offer();
        self.signal(name, MessageEnvelope::FwdIngestOffer { origin: origin(name), sdp });
        self.sharers.push(Sharer { name, tag, end, mid, pending: Some(pending) });
    }

    async fn watch(&mut self, viewer: &'static str, of: &'static str) {
        self.watches.push(Watch { viewer, of, end: End::new().await });
        self.signal(viewer, MessageEnvelope::FwdAttach { origin: origin(of) });
    }

    fn leave(&mut self, viewer: &str, of: &str) {
        self.signal(viewer, MessageEnvelope::FwdDetach { origin: origin(of) });
        self.watches.retain(|w| !(w.viewer == viewer && w.of == of));
    }

    fn got(&self, viewer: &str, of: &str) -> usize {
        self.watches.iter().find(|w| w.viewer == viewer && w.of == of).unwrap().end.rtp_in
    }

    /// Takes what the engine sent out.
    fn answer(&mut self) {
        while let Ok(o) = self.out.try_recv() {
            match o.envelope {
                MessageEnvelope::FwdIngestAnswer { origin, sdp } => {
                    assert_eq!(o.to_peer, origin.peer, "an answer goes to who shares");
                    let s = self.sharers.iter_mut().find(|s| s.name == o.to_peer).unwrap();
                    let answer = SdpAnswer::from_sdp_string(&sdp).unwrap();
                    s.end.rtc.sdp_api().accept_answer(s.pending.take().unwrap(), answer).unwrap();
                }
                MessageEnvelope::FwdEgressOffer { origin, sdp } => {
                    let w = self.watches.iter_mut().find(|w| w.viewer == o.to_peer && w.of == origin.peer).unwrap();
                    let offer = SdpOffer::from_sdp_string(&sdp).unwrap();
                    let sdp = w.end.rtc.sdp_api().accept_offer(offer).unwrap().to_sdp_string();
                    self.signal(&o.to_peer, MessageEnvelope::FwdEgressAnswer { origin, sdp });
                }
                e => panic!("{e:?}"),
            }
        }
    }

    async fn step(&mut self) {
        self.answer();
        for s in &mut self.sharers {
            if s.end.connected {
                s.end.send_frame(s.mid, s.tag);
            }
            s.end.step().await;
        }
        for w in &mut self.watches {
            w.end.step().await;
            let tag = self.sharers.iter().find(|s| s.name == w.of).unwrap().tag;
            assert!(w.end.rtp_in == 0 || w.end.last_tag == tag, "{} sees another share than {}'s", w.viewer, w.of);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    async fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let t0 = Instant::now();
        while !done(self) {
            assert!(t0.elapsed() < Duration::from_secs(20), "{what}");
            self.step().await;
        }
    }
}

/// A stranger watches two shares behind the relay's forwarder, and its picture of each
/// goes on while another viewer comes and goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_shares_and_their_viewers_leave_each_other_alone() {
    let mut r = Room::new();
    r.share(ANN, 1, &["stranger", "guest"]).await;
    r.share(BOB, 2, &["stranger"]).await;
    r.watch("stranger", ANN).await;
    r.watch("stranger", BOB).await;
    r.until("the stranger never saw both shares", |r| r.got("stranger", ANN) > 20 && r.got("stranger", BOB) > 20)
        .await;

    for joining in [true, false] {
        if joining {
            r.watch("guest", ANN).await;
            r.until("the guest never saw the share", |r| r.got("guest", ANN) > 20).await;
        } else {
            r.leave("guest", ANN);
        }
        let before = (r.got("stranger", ANN), r.got("stranger", BOB));
        r.until("a share stopped at a viewer who only stayed", |r| {
            r.got("stranger", ANN) > before.0 + 100 && r.got("stranger", BOB) > before.1 + 100
        })
        .await;
    }
}

/// A viewer promoted to its own engine connects a moment after the sharer's ingest, whose
/// first keyframe it then misses. The engine's first ask finds no stream to ask on, and
/// that must not hold the viewer's own ask back for a second.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_connecting_just_after_its_ingest_gets_a_keyframe_at_once() {
    let mut r = Room::new();
    r.share(ANN, 1, &["head"]).await;
    r.watch("head", ANN).await;
    let t0 = Instant::now();
    let (mut ingest_up, mut viewer_up) = (None::<Instant>, None::<Instant>);
    let (mut answered, mut first) = (0, true);
    let waited = loop {
        assert!(t0.elapsed() < Duration::from_secs(20), "no keyframe ever came");
        r.answer();
        let s = &mut r.sharers[0];
        if s.end.connected {
            ingest_up.get_or_insert_with(Instant::now);
            // As an encoder does: a keyframe first, then one for each ask.
            let key = first || s.end.keyframe_asks > answered;
            first = false;
            answered = s.end.keyframe_asks;
            s.end.send_packet(s.mid, s.tag, key);
        }
        s.end.step().await;
        if ingest_up.is_some_and(|t| t.elapsed() > Duration::from_millis(60)) {
            let viewer = &mut r.watches[0].end;
            viewer.step().await;
            if viewer.connected {
                let up = *viewer_up.get_or_insert_with(Instant::now);
                if viewer.keyframes > 0 {
                    break up.elapsed();
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(waited < Duration::from_millis(600), "the viewer waited {waited:?} for a keyframe");
}
