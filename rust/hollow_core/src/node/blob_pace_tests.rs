//! S7 U24: the call throttle's formula, the bucket, the node's body floor.

use super::*;

const KBIT: f64 = 1000.0 / 8.0;

fn load(out_kbps: u64, avail_kbps: Option<u64>, loss: Option<f64>, rtt: Option<u32>) -> CallLoad {
    CallLoad { out_bps: out_kbps * 1000, avail_out_bps: avail_kbps.map(|a| a * 1000), loss_out: loss, rtt_ms: rtt }
}

#[test]
fn s7_the_call_cap_follows_the_formula() {
    let t0 = Instant::now();
    let mut t = Throttle::default();
    assert_eq!(t.cap(t0), None, "no call, no cap");

    // Measured capacity 10 Mbit/s is frozen at the call's start.
    t.note_body(8 * 1024 * 1024, Duration::from_secs_f64(8.0 * 1024.0 * 1024.0 / (10_000.0 * KBIT)));
    t.note_call(true);
    let c = 10_000.0 * KBIT;
    assert!((t.cap(t0).unwrap() - c / 4.0).abs() < 1.0, "no fresh sample yet: a quarter of the capacity");
    t.note_load(load(1_000, Some(9_000), Some(0.0), Some(40)), t0);
    let room = c - 1_000.0 * KBIT - (c / 5.0).max(256.0 * KBIT);
    assert!((t.cap(t0).unwrap() - room).abs() < 1.0, "room = C - call out - headroom");

    // Trouble halves f down to 1/16; a clean sample raises it again by a quarter.
    for _ in 0..10 {
        t.note_load(load(1_000, Some(9_000), Some(0.05), Some(40)), t0);
    }
    assert!((t.cap(t0).unwrap() - (room / 16.0).max(FLOOR_AVG)).abs() < 1.0, "lossy samples: f floors at 1/16");
    t.note_load(load(1_000, Some(9_000), Some(0.0), Some(40)), t0);
    assert!((t.cap(t0).unwrap() - (room * 1.25 / 16.0).max(FLOOR_AVG)).abs() < 1.0, "a clean sample: f x 1.25");
    for _ in 0..20 {
        t.note_load(load(1_000, Some(9_000), Some(0.0), Some(40)), t0);
    }
    assert!((t.cap(t0).unwrap() - room).abs() < 1.0, "f recovers to 1");
    t.note_load(load(1_000, Some(5_000), None, Some(40)), t0);
    assert!(t.cap(t0).unwrap() < room, "available bitrate under 75 % of its start is trouble");
    for _ in 0..20 {
        t.note_load(load(1_000, Some(9_000), None, Some(40)), t0);
    }
    t.note_load(load(1_000, Some(9_000), None, Some(200)), t0);
    assert!(t.cap(t0).unwrap() < room, "rtt past twice its start plus 50 ms is trouble");

    // A call that fills the uplink still leaves the floor.
    t.note_load(load(20_000, Some(9_000), None, Some(40)), t0);
    assert_eq!(t.cap(t0), Some(FLOOR_AVG), "an upload never stops");

    // A stale sample: a quarter of the capacity.
    let later = t0 + Duration::from_secs(11);
    assert!((t.cap(later).unwrap() - c / 4.0).abs() < 1.0);

    // The call ends: no cap at once.
    t.note_call(false);
    assert_eq!(t.cap(later), None);
}

#[test]
fn s7_an_unmeasured_uplink_takes_the_calls_own_estimate() {
    let t0 = Instant::now();
    let mut t = Throttle::default();
    t.note_call(true);
    assert_eq!(t.cap(t0), Some(UNKNOWN_CAPACITY / 4.0), "nothing known: 2 Mbit/s");
    t.note_load(load(100, Some(4_000), None, None), t0);
    let c = 4_000.0 * KBIT;
    let want = (c - 100.0 * KBIT - (c / 5.0).max(256.0 * KBIT)).max(FLOOR_AVG);
    assert!((t.cap(t0).unwrap() - want).abs() < 1.0, "the first sample's available bitrate is C");
}

#[test]
fn s7_below_the_node_floor_bodies_run_at_body_min_and_gaps_make_the_average() {
    assert_eq!(body_plan(None, 1 << 20), (None, Duration::ZERO));
    assert_eq!(body_plan(Some(200_000.0), 1 << 20), (Some(200_000.0), Duration::ZERO));
    let bytes = 16u64 << 20;
    let (rate, gap) = body_plan(Some(FLOOR_AVG), bytes);
    assert_eq!(rate, Some(BODY_MIN), "a body never runs under the node's floor");
    let total = bytes as f64 / BODY_MIN + gap.as_secs_f64();
    assert!((bytes as f64 / total - FLOOR_AVG).abs() < 1.0, "body plus gap average to the cap");
}

#[tokio::test(start_paused = true)]
async fn s7_the_bucket_holds_the_rate_without_spinning() {
    let b = Bucket::default();
    let rate = 100.0 * 1024.0;
    let piece = 16 * 1024u64;
    let start = Instant::now();
    let mut sleeps = 0;
    let pieces = 64;
    for _ in 0..pieces {
        let wait = b.charge(piece, Some(rate), Instant::now());
        if !wait.is_zero() {
            sleeps += 1;
            tokio::time::sleep(wait).await;
        }
    }
    let took = Instant::now().duration_since(start).as_secs_f64();
    let got = (pieces as f64 * piece as f64 - BURST) / took;
    assert!((got - rate).abs() / rate < 0.05, "rate {got} within 5 % of {rate}");
    assert!(sleeps <= pieces, "one sleep per piece at most ({sleeps})");
    assert_eq!(b.charge(piece, None, Instant::now()), Duration::ZERO, "no cap: no wait");
}


/// REVIEW 3 (S7 code review): two lanes sharing the bucket at `body_plan`'s rate would each
/// average half of BODY_MIN, under blobd's MIN_BODY_RATE (64 KiB/s), and the node would cut
/// both; so in a call the device runs ONE body at a time (`blob_place::body_turn`). Bodies
/// that take turns each keep the floor even at the lowest cap, and the gaps between them
/// bring the device's average down to that cap.
#[test]
fn s7_rev_two_lanes_in_a_call_each_keep_the_nodes_body_floor() {
    let (rate, _) = body_plan(Some(FLOOR_AVG), 0);
    let b = Bucket::default();
    let t0 = Instant::now();
    let mut now = t0;
    let body = 4 * 1024 * 1024u64;
    let mut each = Vec::new();
    for _lane in 0..2 {
        let start = now;
        let mut sent = 0;
        while sent < body {
            now += b.charge(THROTTLED_PIECE, rate, now);
            sent += THROTTLED_PIECE;
        }
        each.push(body as f64 / now.saturating_duration_since(start).as_secs_f64());
        now += body_plan(Some(FLOOR_AVG), body).1;
    }
    for e in each {
        assert!(e >= 64.0 * 1024.0, "a body averaged {e:.0} B/s, under the node's 65536 B/s floor");
    }
    let avg = 2.0 * body as f64 / now.saturating_duration_since(t0).as_secs_f64();
    assert!((avg - FLOOR_AVG).abs() / FLOOR_AVG < 0.05, "the device averages its cap ({avg:.0} B/s)");
}

/// A voice call's estimate stays at a few hundred kbit/s on any line, so taken as the
/// uplink it held an upload at the floor for the whole call (S9 J8).
#[test]
fn s9_a_voice_calls_low_estimate_is_not_the_uplink() {
    let t0 = Instant::now();
    let cap_after = |loads: &[CallLoad]| {
        let mut t = Throttle::default();
        t.note_call(true);
        loads.iter().for_each(|l| t.note_load(*l, t0));
        t.cap(t0).unwrap()
    };
    let room = |c: f64, out_kbps: f64| c - out_kbps * KBIT - (c / 5.0).max(HEADROOM_MIN);
    let voice = load(40, Some(300), Some(0.0), Some(30));
    assert!((cap_after(&[voice]) - room(UNKNOWN_CAPACITY, 40.0)).abs() < 1.0, "voice: the guess, not 300 kbit/s");
    // A call that fills most of its low estimate shows a thin line.
    let thin = load(450, Some(800), Some(0.0), Some(30));
    assert!((cap_after(&[thin]) - room(800.0 * KBIT, 450.0).max(FLOOR_AVG)).abs() < 1.0, "a thin line is believed");
    // The estimate climbs as the camera starts, and the best one stands.
    let video = load(1_000, Some(8_000), Some(0.0), Some(30));
    assert!((cap_after(&[voice, video]) - room(8_000.0 * KBIT, 1_000.0)).abs() < 1.0, "a later, higher estimate counts");
    let dipped = load(1_000, Some(7_000), Some(0.0), Some(30));
    assert!((cap_after(&[video, dipped]) - room(8_000.0 * KBIT, 1_000.0)).abs() < 1.0, "a dip lowers nothing here");
    // A measured line is never judged by the call's estimate.
    let mut t = Throttle::default();
    t.note_body(8 * 1024 * 1024, Duration::from_secs_f64(8.0 * 1024.0 * 1024.0 / (4_000.0 * KBIT)));
    t.note_call(true);
    t.note_load(load(1_000, Some(50_000), Some(0.0), Some(30)), t0);
    assert!((t.cap(t0).unwrap() - room(4_000.0 * KBIT, 1_000.0)).abs() < 1.0, "what we measured stands");
    // The next call starts from nothing.
    t = Throttle::default();
    t.note_call(true);
    t.note_load(video, t0);
    t.note_call(false);
    t.note_call(true);
    assert_eq!(t.cap(t0), Some(UNKNOWN_CAPACITY / 4.0), "an old call's estimate is gone");
}

/// Five minutes of a call sending `out` kbit/s and an upload at its cap on an uplink of
/// `line` kbit/s, a sample every two seconds: how many samples lost packets to the upload,
/// and its average kbit/s. The line drops what is over it.
fn call_on(t: &mut Throttle, line: f64, out: u64) -> (usize, f64) {
    let mut now = Instant::now();
    t.note_call(true);
    t.note_sent(0, now);
    let (mut over, mut up_sum) = (0, 0.0);
    for _ in 0..150 {
        let up = t.cap(now).unwrap() / KBIT;
        now += Duration::from_secs(2);
        t.note_sent((up * KBIT * 2.0) as u64, now);
        let total = up + out as f64;
        let lost = ((total - line) / total).max(0.0);
        over += usize::from(lost > 0.02);
        up_sum += up;
        t.note_load(load(out, Some(300), Some(lost), Some(if lost > 0.0 { 400 } else { 40 })), now);
    }
    (over, up_sum / 150.0)
}

/// A line slower than we think, guessed or measured on another network, is found the first
/// time the upload overruns it and stays found: the call is not broken every few seconds.
#[test]
fn s9_a_thin_line_is_found_and_stays_found() {
    for line in [2_000.0, 1_500.0, 1_000.0, 700.0] {
        let (over, up) = call_on(&mut Throttle::default(), line, 40);
        assert!(over <= 5, "{line} kbit/s: {over} of 150 samples lose packets to our own upload");
        assert!(up > line * 0.5, "{line} kbit/s: the upload is left {up:.0} kbit/s");
    }
    // 16 MiB parts to a node at home at 100 MB/s, then a call on a phone's 5 Mbit/s.
    let mut t = Throttle::default();
    t.note_body(16 * 1024 * 1024, Duration::from_secs_f64(16.0 * 1024.0 * 1024.0 / 100_000_000.0));
    let (over, up) = call_on(&mut t, 5_000.0, 300);
    assert!(over <= 5, "{over} of 150 samples lose packets on the slower network");
    assert!(up > 2_500.0, "the upload is left {up:.0} kbit/s");
    // A video call takes more than half of the line: what it sends is the line's too.
    let mut video = Throttle::default();
    video.note_body(8 * 1024 * 1024, Duration::from_secs_f64(8.0 * 1024.0 * 1024.0 / (2_000.0 * KBIT)));
    let (over, up) = call_on(&mut video, 1_500.0, 800);
    assert!(over <= 5 && up > 300.0, "{over} of 150 samples lose packets, the upload is left {up:.0} kbit/s");
    // The next call starts from what was measured, not from what the last one found.
    t.note_call(false);
    t.note_call(true);
    assert_eq!(t.cap(Instant::now()), Some(100_000_000.0 / 4.0));
}

/// Trouble says nothing about our line while nothing of ours is going out, and one blip on
/// a fast line is won back within the call.
#[test]
fn s9_trouble_that_is_not_ours_costs_little() {
    let fast = || {
        let mut t = Throttle::default();
        t.note_body(8 * 1024 * 1024, Duration::from_secs_f64(8.0 * 1024.0 * 1024.0 / (20_000.0 * KBIT)));
        t.note_call(true);
        t
    };
    let (clean, bad) = (load(40, Some(300), Some(0.0), Some(40)), load(40, Some(300), Some(0.2), Some(40)));
    let mut now = Instant::now();
    let mut t = fast();
    t.note_load(clean, now);
    let room = t.cap(now).unwrap();
    for l in [bad, bad, bad].into_iter().chain([clean; 20]) {
        now += Duration::from_secs(2);
        t.note_load(l, now);
    }
    assert!((t.cap(now).unwrap() - room).abs() < 1.0, "no upload was going: the line is as fast as before");

    let mut t = fast();
    let mut run = |t: &mut Throttle, l: CallLoad| {
        let up = t.cap(now).unwrap();
        now += Duration::from_secs(2);
        t.note_sent((up * 2.0) as u64, now);
        t.note_load(l, now);
        t.cap(now).unwrap()
    };
    run(&mut t, clean);
    // It lasts: only the first sample shows the line, the next show what we slowed to.
    for _ in 0..3 {
        run(&mut t, bad);
    }
    let after = (0..15).map(|_| run(&mut t, clean)).last().unwrap();
    assert!(after < room * 0.8, "what got through is believed: {after:.0} of {room:.0}");
    assert!(after > room * 0.5, "and nothing less: {after:.0} of {room:.0}");
    let later = (0..120).map(|_| run(&mut t, clean)).last().unwrap();
    assert!((later - room).abs() < 1.0, "won back: {later:.0} of {room:.0}");
}
