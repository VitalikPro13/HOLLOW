use super::*;

const WINDOW: u64 = 15;

/// Seconds of the real windows in this build's shortened ones.
fn s(secs: u64) -> Duration {
    file_stream_return_window().mul_f64(secs as f64 / WINDOW as f64)
}

fn header(sender: &str, since: Instant) -> PendingFileStream {
    PendingFileStream {
        aes_key: String::new(),
        aes_nonce: String::new(),
        file_name: String::new(),
        ext: String::new(),
        sender: sender.into(),
        server_id: String::new(),
        channel_id: String::new(),
        message_id: String::new(),
        is_image: true,
        width: None,
        height: None,
        retry_count: 0,
        size: 1,
        pushed: true,
        tapped: false,
        stale_push: None,
        stopped: false,
        reasks: 0,
        since,
        lost: false,
        soon: false,
        old_keys: Vec::new(),
    }
}

type Held = HashMap<String, PendingFileStream>;

fn album(sender: &str, n: usize, at: Instant) -> Held {
    (0..n).map(|i| (format!("{sender}{i:02}"), header(sender, at + Duration::from_micros(i as u64)))).collect()
}

type No = fn(&str) -> bool;
type NotBare = fn(&PendingFileStream) -> bool;

/// What is due at `now` for a node that looked a moment before too, as it does on its tick.
fn due<T>(r: &mut PushRepair, held: &Held, streams: &HashMap<String, T>, gone: No, bare: NotBare, asking: No, now: Instant) -> Vec<(String, String)> {
    let early = r.due(held, streams, "us", gone, bare, asking, now - s(1) / 2);
    if early.is_empty() { r.due(held, streams, "us", gone, bare, asking, now) } else { early }
}

/// What is asked for at `now`, as the node marks it asked.
fn ask(r: &mut PushRepair, held: &mut Held, now: Instant) -> Vec<String> {
    let mut asked: Vec<String> = due(r, held, &HashMap::<String, ()>::new(), |_| false, |_| false, |_| false, now).into_iter().map(|(f, _)| f).collect();
    for f in &asked {
        let p = held.get_mut(f).unwrap();
        (p.lost, p.soon, p.since, p.reasks) = (false, false, now, p.reasks + 1);
    }
    asked.sort();
    asked
}

fn none(r: &mut PushRepair, held: &Held, now: Instant) -> bool {
    due(r, held, &HashMap::<String, ()>::new(), |_| false, |_| false, |_| false, now).is_empty()
}

#[test]
fn a_header_of_the_replay_with_no_bytes_is_asked_for_after_the_window_once() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    let mut held = album("a", 1, t);
    assert!(none(&mut r, &held, t + s(60)), "asked for with no session of ours behind it");
    r.on_session(t);
    assert!(none(&mut r, &held, t + s(14)), "asked for while it could still come");
    assert_eq!(ask(&mut r, &mut held, t + s(16)), ["a00"]);
    assert!(none(&mut r, &held, t + s(10_000)), "asked for twice");
}

/// The silence before our session came back says nothing: the replay of an old header's
/// bytes is still to come.
#[test]
fn a_header_from_long_before_waits_for_the_replay() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    let mut held = album("a", 1, t);
    r.on_session(t + s(60));
    assert!(none(&mut r, &held, t + s(74)), "asked for before its replay had its time");
    assert!(r.keep_ask(&mut album("a", 1, t), "a00", "a", |_| false, |_| false, t + s(62)).is_some(), "a tap goes out before the replay");
    assert_eq!(ask(&mut r, &mut held, t + s(76)), ["a00"]);
}

/// A file somebody asked for is cut by our outage as a push is: once for each session, never
/// while the ask itself is still out, and never past what a cut stream is asked for.
#[test]
fn an_asked_file_is_asked_for_again_once_a_session() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    let mut held = album("a", 1, t);
    held.get_mut("a00").unwrap().pushed = false;
    r.on_session(t);
    let out = due(&mut r, &held, &HashMap::<String, ()>::new(), |_| false, |_| false, |f| f == "a00", t + s(60));
    assert!(out.is_empty(), "its ask still waits for an answer");
    let mut asks = 0;
    for session in 0..10 {
        let at = t + s(10_000 * session);
        r.on_session(at);
        for after in [16, 40, 2_000] {
            asks += ask(&mut r, &mut held, at + s(after)).len();
        }
        assert_eq!(asks as u64, (session + 1).min(super::super::file_handler::FILE_STREAM_REASKS as u64));
    }
}

/// While our session is away nothing can be heard and no ask could leave.
#[test]
fn nothing_is_judged_while_our_session_is_away() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let mut held = album("a", 3, t);
    held.get_mut("a01").unwrap().lost = true;
    r.on_session_away();
    assert!(r.keep_ask(&mut held, "a02", "a", |_| false, |_| false, t + s(60)).is_some(), "a tap beside its replay");
    assert!(none(&mut r, &held, t + s(100)));
    r.on_session(t + s(100));
    assert_eq!(ask(&mut r, &mut held, t + s(101)), ["a01"], "known to be lost");
    assert_eq!(ask(&mut r, &mut held, t + s(106)), ["a02"], "the tap");
    assert_eq!(ask(&mut r, &mut held, t + s(116)), ["a00"]);
}

/// A node that was busy looks before it reads what waits for it: the silence it finds must
/// last until its next look.
#[test]
fn a_silence_is_believed_at_the_second_look() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let held = album("a", 1, t);
    let look = |r: &mut PushRepair, at: Instant| r.due(&held, &HashMap::<String, ()>::new(), "us", |_| false, |_| false, |_| false, at).len();
    assert_eq!(look(&mut r, t + s(20)), 0, "the first look");
    r.heard("a", "a00", || Some(held["a00"].since), t + s(20));
    assert_eq!(look(&mut r, t + s(21)), 0, "its bytes had only waited for us");
    assert_eq!(look(&mut r, t + s(36)), 0);
    assert_eq!(look(&mut r, t + s(37)), 1);
}

#[test]
fn a_live_push_after_the_replay_is_never_asked_for_unasked() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    assert!(none(&mut r, &album("a", 1, t + s(17)), t + s(500)));
}

#[test]
fn a_replayed_header_whose_stream_runs_is_left_alone() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let held = album("a", 1, t);
    let runs = HashMap::from([(file_stream_id("a00", "a", "us"), ())]);
    assert!(due(&mut r, &held, &runs, |_| false, |_| false, |_| false, t + s(60)).is_empty(), "its stream runs");
    let mut lost = album("a", 1, t);
    lost.get_mut("a00").unwrap().lost = true;
    assert!(due(&mut r, &lost, &runs, |_| false, |_| false, |_| false, t + s(60)).is_empty(), "its holder sends it again by itself");
    assert_eq!(due(&mut r, &held, &HashMap::<String, ()>::new(), |_| false, |_| false, |_| false, t + s(60)).len(), 1);
}

/// A vaulted file's header comes with no bytes on purpose: no repair and no waiting for it.
#[test]
fn a_header_sent_without_bytes_is_never_waited_for() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let mut held = album("a", 1, t);
    assert!(due(&mut r, &held, &HashMap::<String, ()>::new(), |_| false, |_| true, |_| false, t + s(60)).is_empty());
    assert!(r.keep_ask(&mut held, "a00", "a", |_| false, |_| true, t + s(1)).is_none());
    assert!(held["a00"].pushed && !held["a00"].soon);
}

#[test]
fn a_lost_file_is_asked_for_at_once_but_never_a_stopped_or_an_exhausted_one() {
    let t = Instant::now();
    let mut held = album("a", 3, t);
    held.values_mut().for_each(|p| p.lost = true);
    held.get_mut("a01").unwrap().stopped = true;
    held.get_mut("a02").unwrap().reasks = super::super::file_handler::FILE_STREAM_REASKS;
    assert_eq!(ask(&mut PushRepair::default(), &mut held, t), ["a00"]);
}

#[test]
fn a_channel_push_is_asked_for_only_while_its_channel_is_on_screen() {
    let _g = super::super::resolver::test_lock();
    let _screen = super::super::on_screen::OnScreenReset;
    let t = Instant::now();
    let mut held = album("a", 2, t);
    for p in held.values_mut() {
        (p.server_id, p.channel_id, p.lost) = ("srv".into(), "general".into(), true);
    }
    // Somebody asked for the second one: that ask is served wherever they look now.
    (held.get_mut("a01").unwrap().pushed, held.get_mut("a01").unwrap().soon) = (false, true);
    super::super::on_screen::set_channels_on_screen([]);
    assert_eq!(ask(&mut PushRepair::default(), &mut held, t), ["a01"]);
    super::super::on_screen::set_channels_on_screen([("srv".to_string(), "general".to_string())]);
    assert_eq!(ask(&mut PushRepair::default(), &mut held, t), ["a00"], "back on screen");
}

/// An ask the app's sweep made is kept for a channel on screen; one somebody tapped goes out
/// wherever they look now.
#[test]
fn e16mg3_a_kept_sweep_waits_for_the_screen_and_a_tap_does_not() {
    let _g = super::super::resolver::test_lock();
    let _screen = super::super::on_screen::OnScreenReset;
    let t = Instant::now();
    let mut r = PushRepair::default();
    let mut held = album("a", 2, t);
    for p in held.values_mut() {
        (p.server_id, p.channel_id) = ("srv".into(), "general".into());
    }
    for f in ["a00", "a01"] {
        assert!(r.keep_ask(&mut held, f, "a", |_| false, |_| false, t + s(1)).is_some(), "SETUP {f} is kept");
    }
    held.get_mut("a01").unwrap().tapped = true;
    super::super::on_screen::set_channels_on_screen([]);
    let gone = due(&mut PushRepair::default(), &held, &HashMap::<String, ()>::new(), |_| true, |_| false, |_| false, t + s(2));
    assert_eq!(gone.into_iter().map(|(f, _)| f).collect::<Vec<_>>(), ["a01"], "their holder went");
    assert_eq!(ask(&mut r, &mut held, t + s(6)), ["a01"]);
    assert!(none(&mut r, &held, t + s(60)));
    super::super::on_screen::set_channels_on_screen([("srv".to_string(), "general".to_string())]);
    assert_eq!(ask(&mut r, &mut held, t + s(61)), ["a00"], "back on screen");
}

/// A 0.15.2 holder on a slow uplink sends an album one file after another, 12 s each: no
/// photo still in its queue is asked for, by the replay's rule or by somebody's ask.
#[test]
fn a_photo_in_a_slow_holders_queue_is_not_asked_for() {
    for wanted in [false, true] {
        let t = Instant::now();
        let mut r = PushRepair::default();
        r.on_session(t);
        let mut held = album("a", 10, t);
        for i in 0..10 {
            let id = format!("a{i:02}");
            for tick in 0..6 {
                let now = t + s(12 * i + 2 * tick);
                r.heard("a", &id, || Some(held[&id].since), now);
                if wanted {
                    for j in i..10 {
                        assert!(r.keep_ask(&mut held, &format!("a{j:02}"), "a", |_| false, |_| false, now + s(1)).is_some(), "photo {j} asked for while {i} comes");
                    }
                }
                assert!(none(&mut r, &held, now + s(1)), "photo {i}, tick {tick}, wanted {wanted}");
            }
            held.remove(&id);
        }
    }
}

/// The tenth photo was never sent: the nine before it keep it waiting only while they come.
#[test]
fn a_photo_never_sent_is_asked_for_once_the_nine_before_it_are_here() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let mut held = album("a", 10, t);
    for i in 0..9 {
        let id = format!("a{i:02}");
        r.heard("a", &id, || Some(held[&id].since), t + s(4 * i));
        assert!(none(&mut r, &held, t + s(4 * i)));
        held.remove(&id);
    }
    assert!(none(&mut r, &held, t + s(46)));
    assert_eq!(ask(&mut r, &mut held, t + s(48)), ["a09"]);
}

/// Photos posted after it are no reason to wait: their stream starts only behind its own.
#[test]
fn a_photo_that_was_passed_over_does_not_wait_for_later_ones() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let mut held = album("a", 10, t);
    let passed = held.remove("a00").unwrap();
    let mut one = Held::from([("a00".to_string(), passed)]);
    for tick in 0..8 {
        r.heard("a", "a05", || Some(held["a05"].since), t + s(2 * tick));
    }
    assert_eq!(ask(&mut r, &mut one, t + s(16)), ["a00"]);
}

/// A sender that never falls silent keeps nobody waiting for ever.
#[test]
fn the_wait_behind_others_ends() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.on_session(t);
    let mut held = album("a", 1, t);
    let keep_busy = |r: &mut PushRepair, held: &Held, at: Duration| {
        r.heard("a", "other", || None, t + at);
        none(r, held, t + at)
    };
    assert!(keep_busy(&mut r, &held, BEHIND_AT_MOST - Duration::from_millis(1)));
    assert!(r.keep_ask(&mut held.clone_one(), "a00", "a", |_| false, |_| false, t + BEHIND_AT_MOST).is_none(), "a tap past the bound goes out");
    r.heard("a", "other", || None, t + BEHIND_AT_MOST);
    assert_eq!(ask(&mut r, &mut held, t + BEHIND_AT_MOST + s(1)), ["a00"]);
}

trait CloneOne {
    fn clone_one(&self) -> Held;
}
impl CloneOne for Held {
    fn clone_one(&self) -> Held {
        self.iter().map(|(f, p)| (f.clone(), PendingFileStream { ..header(&p.sender, p.since) })).collect()
    }
}

#[test]
fn a_tap_waits_for_a_fresh_push_and_goes_out_once_it_is_silent() {
    let t = Instant::now();
    let r = PushRepair::default();
    let tap = |held: &mut Held, gone: bool, at: u64| r.keep_ask(held, "a00", "a", |_| gone, |_| false, t + s(at)).is_some();
    assert!(tap(&mut album("a", 1, t), false, 1), "1 s: the bytes may be right behind");
    let mut answer = album("a", 1, t);
    answer.get_mut("a00").unwrap().pushed = false;
    assert!(tap(&mut answer, false, 1), "the answer to an earlier ask may be, too");
    assert!(!tap(&mut album("a", 1, t), false, 10), "10 s of silence: it goes out");
    assert!(!tap(&mut album("a", 1, t), true, 1), "its holder is gone");
    for (what, change) in [
        ("lost", (|p| p.lost = true) as fn(&mut PendingFileStream)),
        ("stopped", |p| p.stopped = true),
    ] {
        let mut held = album("a", 1, t);
        change(held.get_mut("a00").unwrap());
        assert!(!tap(&mut held, false, 1), "{what}: it goes out at once");
    }
    assert!(!tap(&mut Held::new(), false, 1), "a file with no header here");
    let other = r.keep_ask(&mut album("a", 1, t), "a00", "b", |_| false, |_| false, t + s(1));
    assert!(other.is_none(), "another holder is asked at once, whatever this one sends");
}

/// What a kept tap comes to: once, a second tap costs nothing more, and at once when the
/// holder goes.
#[test]
fn a_kept_tap_is_served_once() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    let mut held = album("a", 1, t);
    for at in [1, 2] {
        assert_eq!(r.keep_ask(&mut held, "a00", "a", |_| false, |_| false, t + s(at)).as_deref(), Some("a"));
    }
    assert!(none(&mut r, &held, t + s(4)));
    assert_eq!(due(&mut r, &held, &HashMap::<String, ()>::new(), |_| true, |_| false, |_| false, t + s(3)).len(), 1, "its holder went");
    let mut r = PushRepair::default();
    assert_eq!(ask(&mut r, &mut held, t + s(6)), ["a00"]);
    assert!(none(&mut r, &held, t + s(1_000)));
}

/// Eight at a time from one device and 24 in all; a file that lands or is refused makes
/// room, and so does an ask nobody serves.
#[test]
fn the_asks_are_spread() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    let mut held = Held::new();
    for holder in ["a", "b", "c", "d"] {
        held.extend(album(holder, 10, t));
    }
    held.values_mut().for_each(|p| p.lost = true);
    let first = ask(&mut r, &mut held, t);
    assert_eq!(first.len(), OPEN_IN_ALL);
    for holder in ["a", "b", "c", "d"] {
        assert!(first.iter().filter(|f| f.starts_with(holder)).count() <= OPEN_PER_HOLDER);
    }
    assert!(none(&mut r, &held, t));
    held.remove(&first[0]);
    held.get_mut(&first[1]).unwrap().reasks = 0;
    assert_eq!(ask(&mut r, &mut held, t).len(), 2);
    assert!(!ask(&mut r, &mut held, t + OPEN_AT_MOST).is_empty(), "an unserved ask blocks the rest for ever");
}

#[test]
fn what_we_heard_is_bounded_and_forgotten() {
    let t = Instant::now();
    let mut r = PushRepair::default();
    r.heard("a", "running", || None, t + Duration::from_millis(1));
    for i in 0..500u64 {
        r.heard("a", &format!("small{i}"), || None, t);
    }
    assert_eq!(r.heard["a"].len(), HEARD_PER_DEVICE);
    assert!(r.heard["a"].iter().any(|h| h.id == "running"), "the quietest gives way");
    r.heard("a", "running", || Some(t), t);
    let running = r.heard["a"].iter().find(|h| h.id == "running").unwrap();
    assert_eq!((running.header, running.at), (Some(t), t + Duration::from_millis(1)), "its header came later, its latest bytes stay");
    none(&mut r, &Held::new(), t + s(16));
    assert!(r.heard.is_empty());
}
