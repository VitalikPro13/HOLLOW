use super::*;
use crate::node::file_handler::WebrtcSend;
use crate::node::ws_stream_transfer::{hold_relay_answer, hold_relay_places, HeldRelayPlaces, StreamKind, MAX_RELAY_STREAMS};

fn send(to: &str, bytes: u64, rank: RelayRank, kind: StreamKind) -> WebrtcSend {
    WebrtcSend { target: to.into(), kind, path: "x".into(), total_size: bytes, rank, since: Instant::now(), asked_file: None, shard_of: None }
}

/// `n` files `to` asked for, on their way over its data channel.
fn files(n: usize, to: &str, bytes: u64) -> WebrtcSends {
    (0..n).map(|i| (format!("{to}{i}"), send(to, bytes, RelayRank::Member, StreamKind::File))).collect()
}

fn set(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

fn rooms(ids: &[&str]) -> HashMap<String, HashSet<String>> {
    HashMap::from([("room".to_string(), set(ids))])
}

/// One identity has one share of the files we send it, over both lanes and all its devices,
/// in number and in bytes. Shards on a data channel have their own; our devices have none.
#[test]
fn an_identity_has_one_share_of_our_file_sends() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, bob_two, carol) = ("fs-us", "fs-bob", "fs-bob-2", "fs-carol");
    crate::node::resolver::update(bob_two, bob);
    let peers = set(&[bob, bob_two, carol]);
    let judged = |sends: &WebrtcSends, asker: &str, len: u64| admits(us, asker, "new", len, false, &peers, sends);

    let mut sends = files(FILES_PER_ASKER - 1, bob, 1);
    sends.insert("push".into(), send(bob, 1, RelayRank::Own, StreamKind::File));
    sends.insert("shard".into(), send(bob, FILE_BYTES_PER_ASKER, RelayRank::Member, StreamKind::Shard { shard_index: 0 }));
    assert_eq!(judged(&sends, bob, 1), FileAdmit::Start, "a push of ours or a shard took a file's place");
    sends.insert("last".into(), send(bob_two, 1, RelayRank::Member, StreamKind::File));
    assert_eq!(judged(&sends, bob, 1), FileAdmit::Later, "no bound on the number");
    assert_eq!(judged(&sends, bob_two, 1), FileAdmit::Later, "a second device brings a second share");
    assert_eq!(judged(&sends, carol, 1), FileAdmit::Start, "one member's share shut another out");

    // An album of ten of the largest goes at once.
    let largest = DEFAULT_MAX_FILE_SIZE;
    assert_eq!(judged(&files(9, bob, largest), bob, largest), FileAdmit::Start);
    assert_eq!(judged(&files(12, bob, largest), bob, 1), FileAdmit::Later, "no bound on the bytes");
    assert_eq!(judged(&WebrtcSends::new(), bob, FILE_BYTES_PER_ASKER + 1), FileAdmit::Start, "one file alone always goes");

    let places = hold_relay_places(us, bob);
    assert_eq!(judged(&files(FILES_PER_ASKER - MAX_RELAY_STREAMS_PER_ASKER, bob, 1), bob, 1), FileAdmit::Later, "a share per lane");
    drop(places);
    crate::node::resolver::update("fs-us-2", us);
    let ours = set(&["fs-us-2"]);
    assert_eq!(admits(us, "fs-us-2", "new", 1, false, &ours, &files(200, "fs-us-2", largest)), FileAdmit::Start, "our own other device waits");
}

/// On the relay files leave places for shards, but one that takes over its own stream's
/// place is never held back by the others.
#[test]
fn files_leave_relay_places_for_shards() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob) = ("fs-relay-us", "fs-relay-bob");
    let judged = |id: &str| admits(us, bob, id, 1, false, &HashSet::new(), &WebrtcSends::new());
    assert_eq!(judged("new"), FileAdmit::Start);
    let places = hold_relay_places(us, bob);
    assert_eq!(judged(&format!("{:064x}", 1)), FileAdmit::Running);
    crate::node::ws_stream_transfer::orphan_relay_streams_to(us, bob);
    assert_eq!(judged(&format!("{:064x}", 1)), FileAdmit::Start, "a device back from hiding waits behind its own stale streams");
    drop(places);
    let half = crate::node::ws_stream_transfer::hold_some_relay_places(us, bob, RELAY_PLACES_FOR_FILES);
    assert_eq!(judged("new"), FileAdmit::Later, "files took the places left for shards");
    let over_channel = admits(us, bob, "new", 1, false, &set(&[bob]), &WebrtcSends::new());
    assert_eq!(over_channel, FileAdmit::Start, "a data channel waits for relay places");
    drop(half);
}

/// Answers to everyone together are bounded on the data channels; past that they ride the
/// relay. What we send of our own accord, or to our own devices, neither counts nor moves.
#[test]
fn all_answers_together_are_bounded_on_the_data_channels() {
    let _g = crate::node::resolver::test_lock();
    let us = "fs-all-us";
    crate::node::resolver::update("fs-all-us-2", us);
    let peers = set(&["p0", "p1", "p2", "fresh", "fs-all-us-2"]);
    let third = CHANNEL_STAGED_BYTES / 3;
    let mut sends = WebrtcSends::new();
    sends.insert("own".into(), send("p0", CHANNEL_STAGED_BYTES, RelayRank::Own, StreamKind::File));
    sends.insert("sibling".into(), send("fs-all-us-2", CHANNEL_STAGED_BYTES, RelayRank::Member, StreamKind::File));
    sends.insert("a".into(), send("p0", third, RelayRank::Member, StreamKind::File));
    sends.insert("b".into(), send("p1", third, RelayRank::Member, StreamKind::Shard { shard_index: 1 }));
    let relay = |to: &str, rank: RelayRank, len: u64, sends: &WebrtcSends| rides_relay(us, &peers, sends, to, "new", rank, len);
    assert!(!relay("fresh", RelayRank::Member, third, &sends), "it still fits");
    sends.insert("c".into(), send("p2", third, RelayRank::Member, StreamKind::File));
    assert!(relay("fresh", RelayRank::Member, third, &sends), "no bound over all members");
    assert!(!relay("fresh", RelayRank::Own, third, &sends), "members' asks moved our own send");
    assert!(!relay("fs-all-us-2", RelayRank::Member, third, &sends), "members' asks moved our own device's answer");
    let half = crate::node::ws_stream_transfer::hold_some_relay_places(us, "fresh", RELAY_PLACES_FOR_FILES);
    assert_eq!(admits(us, "fresh", "new", third, false, &peers, &sends), FileAdmit::Later, "judged for a data channel it does not ride");
    drop(half);
}

/// What waits is bounded for one identity and in all, fairly, and not for ever.
#[test]
fn waiting_file_asks_are_bounded_and_fair() {
    let _g = crate::node::resolver::test_lock();
    let mut waiting = WaitingFileAsks::default();
    crate::node::resolver::update("greedy-2", "greedy");
    let of = |w: &WaitingFileAsks, asker: &str| w.asks.iter().filter(|a| a.asker == asker).count();
    waiting.want("greedy", "f0", 1, false);
    waiting.want("greedy", "f0", 1, false);
    assert_eq!(waiting.asks.len(), 1, "an ask repeated waits twice");
    for i in 0..WAITING_PER_ASKER + 10 {
        waiting.want(if i % 2 == 0 { "greedy" } else { "greedy-2" }, &format!("f{i}"), 1, false);
    }
    assert_eq!(waiting.asks.len(), WAITING_PER_ASKER, "a second device brings a second share");
    for n in 0..WAITING_MAX {
        waiting.want(&format!("m{}", n % 5), &format!("g{n}"), 1, false);
    }
    assert_eq!(waiting.asks.len(), WAITING_MAX);
    waiting.want("late", "h", 1, false);
    assert_eq!((waiting.asks.len(), of(&waiting, "late")), (WAITING_MAX, 1), "a full queue shut a newcomer out");
    assert!(waiting.asks.iter().any(|a| a.file_id == "f0"), "the heaviest gave up its oldest");

    // An answer cut short takes the place of its asker's newest ask, never one more.
    let mut full = WaitingFileAsks::default();
    for i in 0..WAITING_PER_ASKER {
        full.want("greedy", &format!("f{i}"), 1, false);
    }
    full.want("greedy", "cut", 1, true);
    let last = format!("f{}", WAITING_PER_ASKER - 1);
    assert_eq!(full.asks.len(), WAITING_PER_ASKER, "answers cut short grow the queue");
    assert!(full.asks[0].file_id == "cut" && full.asks.iter().all(|a| a.file_id != last), "the asker's oldest ask paid");
}

/// Each identity's oldest ask is judged, so none holds up another; asks nobody can be
/// answered on keep waiting, and those whose device is gone leave.
#[test]
fn a_waiting_ask_goes_once_there_is_room() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, carol) = ("fs-next-us", "fs-next-bob", "fs-next-carol");
    let (peers, here) = (set(&[bob, carol]), rooms(&[bob, carol]));
    let mut waiting = WaitingFileAsks::default();
    let full = files(FILES_PER_ASKER, bob, 1);
    let judge = |w: &mut WaitingFileAsks, asker: &str, f: &str, sends: &WebrtcSends| {
        w.judge(us, asker, f, &crate::node::file_handler::file_stream_id(f, us, asker), 1, &peers, sends)
    };
    for f in ["b1", "b2"] {
        assert_eq!(judge(&mut waiting, bob, f, &full), FileAdmit::Later);
    }
    assert!(waiting.next(us, &here, &peers, &full).is_none());
    waiting.want(carol, "c1", 1, false);
    assert!(waiting.next(us, &here, &peers, &full).is_none(), "looked again at once");
    let look = |w: &mut WaitingFileAsks, here: &HashMap<String, HashSet<String>>, sends: &WebrtcSends| {
        w.look_again = None;
        w.next(us, here, &peers, sends).map(|(_, f)| f)
    };
    assert_eq!(look(&mut waiting, &here, &full).as_deref(), Some("c1"), "one full share held up another member");
    let free = WebrtcSends::new();
    assert_eq!(look(&mut waiting, &rooms(&[carol]), &free), None, "answered a device that is not here");
    assert_eq!(look(&mut waiting, &here, &free).as_deref(), Some("b1"), "the oldest first");

    // A big file that waits is not passed by for its asker's small ones, which would keep
    // taking the room it needs.
    let mut mixed = WaitingFileAsks::default();
    mixed.want(bob, "big", 2 * DEFAULT_MAX_FILE_SIZE, false);
    mixed.want(bob, "small", 1, false);
    assert_eq!(look(&mut mixed, &here, &files(11, bob, DEFAULT_MAX_FILE_SIZE)), None, "a small file passed a big one by");
    assert_eq!(look(&mut mixed, &here, &files(10, bob, DEFAULT_MAX_FILE_SIZE)).as_deref(), Some("big"));

    // Asked again and answered at once, it does not come a second time.
    assert_eq!(judge(&mut waiting, bob, "b2", &free), FileAdmit::Start);
    assert!(waiting.is_empty(), "a served ask still waits");

    waiting.want(bob, "gone", 1, false);
    crate::node::resolver::mark_revoked(&[bob.to_string()]);
    assert_eq!(look(&mut waiting, &here, &free), None, "a removed device was answered");
    crate::node::resolver::note_roster("fs-next-bare");
    waiting.want("fs-next-bare", "bare", 1, false);
    assert_eq!(look(&mut waiting, &rooms(&["fs-next-bare"]), &free), None, "a master id that is no device was answered");
    crate::node::resolver::unmark_revoked(&[bob.to_string()]);
}

/// The time of an ask runs only while its asker is away with nothing on its way from us, on
/// either lane; it starts anew when that ends or the asker asks again.
#[test]
fn an_ask_expires_only_for_an_asker_long_gone() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, bob_two) = ("fs-time-us", "fs-time-bob", "fs-time-bob-2");
    crate::node::resolver::update(bob_two, bob);
    let (peers, here, away) = (set(&[bob]), rooms(&[bob]), rooms(&[]));
    let aged = |by: Duration| {
        let mut waiting = WaitingFileAsks::default();
        waiting.want(bob, "f", 1, false);
        waiting.asks[0].since -= by;
        waiting
    };
    let left = |mut w: WaitingFileAsks, rooms: &HashMap<String, HashSet<String>>, sends: &WebrtcSends| {
        w.next(us, rooms, &peers, sends);
        w.asks.front().map(|a| a.since.elapsed())
    };
    let (full, free) = (files(FILES_PER_ASKER, bob, 1), WebrtcSends::new());
    assert_eq!(left(aged(WAIT_AWAY), &away, &free), None, "an asker long gone still waits");
    assert!(left(aged(WAIT_AWAY / 2), &away, &free).is_some_and(|t| t >= WAIT_AWAY / 2), "its time does not run");
    let anew = |t: Option<Duration>| t.is_some_and(|t| t < WAIT_AWAY / 2);
    assert!(anew(left(aged(WAIT_AWAY), &here, &full)), "an ask of a member who is here expired");
    assert!(anew(left(aged(WAIT_AWAY), &away, &files(1, bob_two, 1))), "it expired with a file on its way over a data channel");
    let relayed = hold_relay_places(us, bob_two);
    assert!(anew(left(aged(WAIT_AWAY), &away, &free)), "it expired with a file on its way over the relay");
    drop(relayed);
    let others = hold_relay_answer(us, "fs-time-dan", "id", "d", RELAY_STAGED_BYTES);
    let mut waits = aged(WAIT_AWAY);
    assert_eq!(waits.next(us, &here, &HashSet::new(), &free), None, "SETUP others fill the relay");
    assert!(anew(waits.asks.front().map(|a| a.since.elapsed())), "a member who is here lost its turn to slow streams of others");
    drop(others);
    let mut again = aged(WAIT_AWAY / 2);
    again.want(bob, "f", 1, false);
    assert!(anew(again.asks.front().map(|a| a.since.elapsed())), "a second ask shortened the wait");
}

/// An asker whose data channel takes nothing holds its asks no longer than its answers
/// stand: each hour a share of them goes, inside the same bound on the disk, until none wait.
#[test]
fn a_stalled_askers_queue_runs_dry() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob) = ("fs-dry-us", "fs-dry-bob");
    let (peers, here) = (set(&[bob]), rooms(&[bob]));
    let id = |f: &str| crate::node::file_handler::file_stream_id(f, us, bob);
    let mut waiting = WaitingFileAsks::default();
    let mut sends = WebrtcSends::new();
    let (mut asked, mut hours) = (0, 0);
    for n in 0..200 {
        let f = format!("f{n}");
        if waiting.judge(us, bob, &f, &id(&f), 1, &peers, &sends) == FileAdmit::Start {
            sends.insert(id(&f), send(bob, 1, RelayRank::Member, StreamKind::File));
            asked += 1;
        }
    }
    while !waiting.is_empty() {
        hours += 1;
        assert!(hours < 5, "{} asks of a stalled asker wait for ever", waiting.asks.len());
        for send in sends.values_mut() {
            send.since -= Duration::from_secs(3600);
        }
        crate::node::file_handler::drop_outlived_sends(&mut sends);
        waiting.look_again = None;
        while let Some((_, f)) = waiting.next(us, &here, &peers, &sends) {
            assert_eq!(waiting.judge(us, bob, &f, &id(&f), 1, &peers, &sends), FileAdmit::Start, "its turn did not count");
            sends.insert(id(&f), send(bob, 1, RelayRank::Member, StreamKind::File));
            asked += 1;
        }
        assert!(sends.len() <= FILES_PER_ASKER, "{} copies on our disk", sends.len());
    }
    assert_eq!((asked, hours), (200, 3), "answers begun, and hours it took");
}

/// One holder's relay, its askers' files as they start, end and are cut short.
struct Relay {
    us: String,
    rooms: HashMap<String, HashSet<String>>,
    waiting: WaitingFileAsks,
    /// (asker, file, bytes, its stream), oldest first.
    held: Vec<(String, String, u64, HeldRelayPlaces)>,
    starts: HashMap<(String, String), usize>,
    cut: usize,
}

impl Relay {
    fn new(us: &str, askers: &[String]) -> Self {
        let rooms = HashMap::from([("r".to_string(), askers.iter().cloned().collect())]);
        Self { us: us.into(), rooms, waiting: Default::default(), held: Vec::new(), starts: HashMap::new(), cut: 0 }
    }

    fn ask(&mut self, m: &str, f: &str, bytes: u64) -> FileAdmit {
        let id = crate::node::file_handler::file_stream_id(f, &self.us, m);
        let admit = self.waiting.judge(&self.us, m, f, &id, bytes, &HashSet::new(), &WebrtcSends::new());
        if admit == FileAdmit::Start {
            let stream = hold_relay_answer(&self.us, m, &id, f, bytes).expect("judged to start");
            self.held.push((m.into(), f.into(), bytes, stream));
            *self.starts.entry((m.into(), f.into())).or_default() += 1;
        }
        let before = self.held.len();
        self.held.retain_mut(|h| !h.3.any_ended());
        self.cut += before - self.held.len();
        self.waiting.take_back(&self.us);
        admit
    }

    /// Hands out every ask there is room for; whoever got one, in order.
    fn turns(&mut self, bytes: impl Fn(&str) -> u64) -> Vec<String> {
        let mut went = Vec::new();
        loop {
            self.waiting.look_again = None;
            let Some((m, f)) = self.waiting.next(&self.us, &self.rooms, &HashSet::new(), &WebrtcSends::new()) else { return went };
            let cut = self.cut;
            assert_eq!(self.ask(&m, &f, bytes(&m)), FileAdmit::Start, "its turn did not count");
            assert_eq!(self.cut, cut, "an ask that waited cut a file off");
            went.push(m);
        }
    }

    /// The oldest stream ends, all of it sent.
    fn end_one(&mut self) -> Option<(String, String)> {
        (!self.held.is_empty()).then(|| self.held.remove(0)).map(|(m, f, ..)| (m, f))
    }
}

/// Members open one channel over the relay together, one after another: every file arrives,
/// and none leaves more than twice, however heavy they all are.
#[test]
fn members_opening_one_channel_together_all_get_every_file() {
    let _g = crate::node::resolver::test_lock();
    for (n, (members, each, mb)) in [(2, 10, 30), (3, 10, 30), (3, 20, 15), (5, 20, 10), (10, 20, 3)].into_iter().enumerate() {
        let names: Vec<String> = (0..members).map(|m| format!("fs-sim-{n}-m{m}")).collect();
        let mut relay = Relay::new(&format!("fs-sim-{n}"), &names);
        let bytes = mb * 1024 * 1024 + 16;
        for m in &names {
            for f in 0..each {
                relay.ask(m, &format!("f{f}"), bytes);
            }
        }
        let mut arrived = HashSet::new();
        relay.turns(|_| bytes);
        while let Some(done) = relay.end_one() {
            assert!(arrived.insert(done), "a file came twice");
            relay.turns(|_| bytes);
        }
        assert_eq!((arrived.len(), relay.waiting.asks.len()), (members * each, 0), "{members} members, {each} files of {mb} MB");
        assert!(relay.cut > 0 && relay.starts.values().all(|n| *n <= 2), "a file left over and over: {} cut", relay.cut);
    }
}

/// Two heavy askers who keep asking never cut a file off twice: a file displaced once keeps
/// its place the next time, and whoever comes then waits.
#[test]
fn a_file_is_cut_off_at_most_once() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob) = ("fs-once-us", "fs-once-bob".to_string());
    let small: Vec<String> = (0..12).map(|n| format!("fs-once-{n}")).collect();
    let mut relay = Relay::new(us, &[vec![bob.clone()], small.clone()].concat());
    let (big, less) = ((RELAY_STAGED_BYTES - BYTES_FOR_SHARDS) / 4, BYTES_FOR_SHARDS + 4);
    for f in 0..4 {
        assert_eq!(relay.ask(&bob, &format!("b{f}"), big), FileAdmit::Start);
    }
    // Each newcomer has less than Bob, so it takes his newest file's place, once per file.
    let mut waited = 0;
    for (n, m) in small.iter().enumerate() {
        let admit = relay.ask(m, "s", less);
        waited += usize::from(admit != FileAdmit::Start);
        if n % 2 == 1 {
            // The small files end, and Bob's comes back.
            relay.held.retain(|h| h.0 == bob);
            relay.turns(|m| if m == bob { big } else { less });
        }
    }
    assert!(relay.cut >= 4 && waited > 0, "SETUP {} cut, {waited} waited", relay.cut);
    let most = relay.starts.iter().filter(|((m, _), _)| *m == bob).map(|(_, n)| *n).max();
    assert_eq!(most, Some(2), "a file was sent over and over");
}

/// An ask that waited, or an answer that was dropped, ends nobody's stream, though a new
/// ask of the same asker would.
#[test]
fn only_a_new_ask_displaces() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, carol) = ("fs-new-us", "fs-new-bob".to_string(), "fs-new-carol".to_string());
    let mut relay = Relay::new(us, &[bob.clone(), carol.clone()]);
    let (none, sends) = (HashSet::new(), WebrtcSends::new());
    for f in 0..4 {
        assert_eq!(relay.ask(&bob, &format!("b{f}"), RELAY_STAGED_BYTES / 4), FileAdmit::Start);
    }
    relay.waiting.want(&carol, "waited", 1, false);
    assert_eq!(relay.turns(|_| 1), Vec::<String>::new(), "an ask that waited displaces");
    assert!(!relay.waiting.dropped(us, &carol, "dropped", "id", 1, true, &none, &sends), "a dropped answer displaces");
    assert_eq!((relay.waiting.asks.len(), relay.held.len()), (2, 4));
    assert_eq!((relay.ask(&carol, "new", 1), relay.cut), (FileAdmit::Start, 1), "a new ask waits behind the heaviest");
}

/// An asker that holds nothing gets the first room there is: what frees up is kept for its
/// big file, whatever small ones a heavy asker waits for or asks for meanwhile.
#[test]
fn an_asker_with_nothing_is_next() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, carol, dan) = ("fs-first-us", "fs-first-bob".to_string(), "fs-first-carol".to_string(), "fs-first-dan".to_string());
    let mut relay = Relay::new(us, &[bob.clone(), carol.clone(), dan.clone()]);
    // One end frees what a small file may take, two what the big one needs.
    let part = RELAY_STAGED_BYTES / 4;
    let (small, big) = (part - BYTES_FOR_SHARDS, 2 * part - BYTES_FOR_SHARDS);
    for f in 0..2 {
        relay.ask(&bob, &format!("b{f}"), part);
        relay.ask(&dan, &format!("d{f}"), part);
    }
    // Every running file was displaced before, so nobody gives way to Carol.
    crate::node::ws_stream_transfer::spare_relay_streams(us);
    for f in 4..8 {
        assert_ne!(relay.ask(&bob, &format!("b{f}"), small), FileAdmit::Start);
    }
    assert_eq!(relay.ask(&carol, "big", big), FileAdmit::RelayFull);
    let size = |m: &str| if m == carol { big } else { small };
    relay.turns(size);
    relay.end_one();
    assert_eq!(relay.turns(size), Vec::<String>::new(), "a heavy asker's waiting file took the room Carol waits for");
    assert_ne!(relay.ask(&bob, "b8", small), FileAdmit::Start, "a heavy asker's new file took the room Carol waits for");
    let (none, sends) = (HashSet::new(), WebrtcSends::new());
    assert!(!relay.waiting.dropped(us, &bob, "b9", "id", small, true, &none, &sends), "a heavy asker's dropped file took it");
    relay.end_one();
    assert_eq!(relay.turns(size), [carol.as_str()]);
    assert_eq!(relay.ask(&bob, "b10", BYTES_FOR_SHARDS + 1), FileAdmit::RelayFull, "SETUP full again");
}

/// The room kept for an asker is the relay's, and kept only from those with as much or more
/// on their way: a data channel, our own device and an asker with less go on.
#[test]
fn room_is_kept_on_the_relay_and_from_heavier_askers() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, carol) = ("fs-kept-us", "fs-kept-bob".to_string(), "fs-kept-carol".to_string());
    let (dan, erin, ours) = ("fs-kept-dan".to_string(), "fs-kept-erin".to_string(), "fs-kept-us-2".to_string());
    crate::node::resolver::update(&ours, us);
    let mut relay = Relay::new(us, &[bob.clone(), carol.clone(), dan.clone(), erin.clone(), ours.clone()]);
    let (none, sends) = (HashSet::new(), WebrtcSends::new());
    let part = RELAY_STAGED_BYTES / 8;
    let keep_for_carol = |relay: &mut Relay| {
        crate::node::ws_stream_transfer::spare_relay_streams(us);
        relay.waiting.look_again = None;
        assert!(relay.waiting.next(us, &relay.rooms, &none, &sends).is_none(), "SETUP carol fits");
        assert_eq!(relay.waiting.kept_for.as_deref(), Some(carol.as_str()), "SETUP");
    };
    for f in 0..4 {
        relay.ask(&bob, &format!("b{f}"), part);
    }
    for f in 0..3 {
        relay.ask(&dan, &format!("d{f}"), part);
    }
    relay.waiting.want(&carol, "big", 2 * part, false);
    keep_for_carol(&mut relay);

    let judge = |w: &mut WaitingFileAsks, m: &str, peers: &HashSet<String>| w.judge(us, m, "f", &format!("id-{m}"), 1, peers, &sends);
    assert_eq!(judge(&mut relay.waiting, &bob, &set(&[&bob])), FileAdmit::Start, "a data channel waits for the relay");
    assert_eq!(judge(&mut relay.waiting, &ours, &none), FileAdmit::Start, "our own device waits");
    for (m, peers) in [(&bob, set(&[&bob])), (&ours, set(&[]))] {
        relay.waiting.want(m, "w", 1, false);
        relay.waiting.look_again = None;
        let next = relay.waiting.next(us, &relay.rooms, &peers, &sends);
        assert_eq!(next.map(|(m, _)| m).as_ref(), Some(m), "held up by the relay's room");
    }

    // Carol has a file on its way now, and Erin none.
    assert_eq!(judge(&mut relay.waiting, &erin, &none), FileAdmit::RelayFull, "an asker who came later goes first");
    relay.waiting.asks.retain(|w| w.asker == carol);
    relay.held.push((carol.clone(), "c".into(), 1, hold_relay_answer(us, &carol, "id-c", "c", 1).expect("room")));
    keep_for_carol(&mut relay);
    assert_eq!(judge(&mut relay.waiting, &erin, &none), FileAdmit::Start, "an asker with less waits for one with more");
    assert_eq!(judge(&mut relay.waiting, &bob, &none), FileAdmit::RelayFull, "SETUP bob has more");

    // Nobody waits any more.
    relay.waiting.asks.clear();
    assert_eq!(judge(&mut relay.waiting, &bob, &none), FileAdmit::Start, "room is kept for an ask that is gone");
}

/// Whoever has nothing on its way and was not served yet does not wait behind the long
/// queues of others, who all have nothing on their way now and then: its small file goes
/// at once, or as soon as a file ends, and never after a full round of theirs.
#[test]
fn a_newcomer_never_waits_behind_long_queues() {
    let _g = crate::node::resolver::test_lock();
    const MB: u64 = 1024 * 1024;
    // Of twenty, eleven had no file yet when the newcomer's turn is first judged.
    for (members, most) in [(5usize, 0), (10, 0), (20, 11)] {
        let us = format!("fs-late-{members}");
        let names: Vec<String> = (0..members).map(|m| format!("{us}-m{m}")).collect();
        let late = format!("{us}-late");
        let mut relay = Relay::new(&us, &[names.clone(), vec![late.clone()]].concat());
        let bytes = |m: &str| if m == late { MB } else { 30 * MB };
        for m in &names {
            for f in 0..30 {
                relay.ask(m, &format!("f{f}"), 30 * MB);
            }
        }
        for _ in 0..5 {
            relay.end_one();
            relay.turns(bytes);
        }
        let mut ended = 0;
        if relay.ask(&late, "s", MB) != FileAdmit::Start {
            loop {
                relay.end_one().expect("it never came");
                ended += 1;
                if relay.turns(bytes).contains(&late) {
                    break;
                }
            }
        }
        println!("newcomer beside {members} members with 30 files of 30 MB: {ended} of them ended first");
        assert!(ended <= most, "{ended} files of {members} others went before a newcomer's");
    }
}

/// Among askers with as much on their way the one served longest ago is next, one never
/// served first, both in the queue and for an answer that would go past it.
#[test]
fn ties_go_to_whoever_was_served_longest_ago() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob, carol, dan) = ("fs-tie-us", "fs-tie-bob".to_string(), "fs-tie-carol".to_string(), "fs-tie-dan".to_string());
    let mut relay = Relay::new(us, &[bob.clone(), carol.clone(), dan.clone()]);
    for m in [&carol, &bob] {
        assert_eq!(relay.ask(m, "first", 1), FileAdmit::Start);
        relay.end_one();
    }
    for m in [&bob, &carol, &dan] {
        relay.waiting.want(m, "f", 1, false);
    }
    let next = |r: &mut Relay| {
        r.waiting.look_again = None;
        r.waiting.next(us, &r.rooms, &HashSet::new(), &WebrtcSends::new()).map(|(m, _)| m)
    };
    assert_eq!([next(&mut relay), next(&mut relay), next(&mut relay)], [Some(dan.clone()), Some(carol.clone()), Some(bob.clone())]);

    // Carol waits for room, and was served before Bob but after Dan.
    let full = hold_relay_answer(us, "fs-tie-erin", "id-e", "e", RELAY_STAGED_BYTES);
    crate::node::ws_stream_transfer::spare_relay_streams(us);
    relay.waiting.want(&carol, "big", 1, false);
    assert_eq!((next(&mut relay), relay.waiting.kept_for.as_deref()), (None, Some(carol.as_str())), "SETUP");
    drop(full);
    let judge = |r: &mut Relay, m: &str| r.waiting.judge(us, m, "g", &format!("id-{m}"), 1, &HashSet::new(), &WebrtcSends::new());
    assert_eq!(judge(&mut relay, &bob), FileAdmit::RelayFull, "whoever was served last went past an asker who waits");
    assert_eq!(judge(&mut relay, &dan), FileAdmit::Start, "whoever was never served waits behind one who was");
}

/// A look at the queue counts what an identity has on its way as an ask is judged: its
/// shards and our own sends fill no share of files, bytes on the relay weigh in its turn,
/// and our own device has no share to fill.
#[test]
fn a_look_counts_what_is_on_its_way() {
    let _g = crate::node::resolver::test_lock();
    let (us, ours, bob, carol) = ("fs-look-us", "fs-look-us-2", "fs-look-bob", "fs-look-carol");
    crate::node::resolver::update(ours, us);
    let (peers, here) = (set(&[ours, bob, carol]), rooms(&[ours, bob, carol]));
    let next = |waiting: &mut WaitingFileAsks, sends: &WebrtcSends| {
        waiting.look_again = None;
        waiting.next(us, &here, &peers, sends).map(|(m, _)| m)
    };
    let of = |to: &str, rank: RelayRank, kind: StreamKind| -> WebrtcSends {
        (0..FILES_PER_ASKER).map(|i| (format!("s{i}"), send(to, 1, rank, kind.clone()))).collect()
    };
    for (to, sends, why) in [
        (bob, of(bob, RelayRank::Member, StreamKind::Shard { shard_index: 0 }), "shards filled the share of files"),
        (bob, of(bob, RelayRank::Own, StreamKind::File), "our own sends filled it"),
        (ours, of(ours, RelayRank::Member, StreamKind::File), "our own device has a share"),
    ] {
        let mut waiting = WaitingFileAsks::default();
        waiting.want(to, "f", 1, false);
        assert_eq!(next(&mut waiting, &sends).as_deref(), Some(to), "{why}");
    }

    // Bob was served before and has nothing on its way, Carol never was and has a file.
    let mut waiting = WaitingFileAsks::default();
    waiting.note_served(bob.into());
    waiting.want(carol, "f", 1, false);
    waiting.want(bob, "f", 1, false);
    let relayed = hold_relay_answer(us, carol, "id-c", "c", 1);
    assert_eq!(next(&mut waiting, &WebrtcSends::new()).as_deref(), Some(bob), "a file on the relay weighs nothing");
    drop(relayed);
}

/// The memory of who was served is bounded, and past the bound it only puts whoever was
/// served longest ago where they stood already.
#[test]
fn the_memory_of_turns_is_bounded() {
    let mut waiting = WaitingFileAsks::default();
    for n in 0..TURNS_KEPT + 5 {
        waiting.note_served(format!("m{n}"));
    }
    waiting.note_served("m6".into());
    assert_eq!(waiting.served.len(), TURNS_KEPT);
    let newest = format!("m{}", TURNS_KEPT + 4);
    assert!(waiting.served.contains_key(&newest) && !waiting.served.contains_key("m4"), "the newest turn was forgotten");
    assert!(waiting.standing("m4", 0) < waiting.standing("m5", 0), "SETUP the first five are forgotten");
    assert!(waiting.standing("m5", 0) < waiting.standing("m7", 0) && waiting.standing("m7", 0) < waiting.standing("m6", 0), "the order changed");
    assert!(waiting.standing("m6", 0) < waiting.standing("m4", 1), "a turn outweighs what is on its way");
}

/// Whether a shard of `bytes` for `m` finds no room, as `vault_ops::shard_admits` judges it.
fn shard_refused(us: &str, m: &str, id: &str, bytes: u64) -> bool {
    let share = share_of(us, m, id, true, &WebrtcSends::new());
    relay_stream_admits(us, m, id, RelayRank::Member, bytes) == RelayAdmit::Busy
        || share.sends >= MAX_RELAY_STREAMS_PER_ASKER
        || (share.sends > 0 && share.bytes + bytes > RELAY_STAGED_BYTES)
}

/// While files wait for a relay that is never empty, one of their askers opens a video: the
/// shards it asks an author for at once find room at nearly every moment. Only the first
/// asks, which wait for nothing, may fill the relay to the brim.
#[test]
fn shards_find_room_while_files_wait() {
    let _g = crate::node::resolver::test_lock();
    const MB: u64 = 1024 * 1024;
    let rows = [(1usize, 40usize, 30u64), (2, 40, 20), (3, 20, 15), (5, 20, 10), (10, 20, 3), (10, 20, 30)];
    for (n, (members, each, mb)) in rows.into_iter().enumerate() {
        let us = format!("fs-shard-{n}");
        let names: Vec<String> = (0..members).map(|m| format!("{us}-m{m}")).collect();
        let viewer = format!("{us}-viewer");
        let mut relay = Relay::new(&us, &[names.clone(), vec![viewer.clone()]].concat());
        for m in &names {
            for f in 0..each {
                relay.ask(m, &format!("f{f}"), mb * MB);
            }
        }
        relay.turns(|_| mb * MB);
        let (mut looks, mut one, mut window, mut outside) = (0, 0, 0, 0);
        loop {
            looks += 1;
            one += usize::from(shard_refused(&us, &names[0], "s", 8 * MB));
            // Together they weigh as one stream of all their bytes.
            let places = MAX_RELAY_STREAMS - crate::node::ws_stream_transfer::relay_streams_running(&us);
            window += usize::from(places < PLACES_FOR_SHARDS || shard_refused(&us, &names[0], "s", BYTES_FOR_SHARDS));
            outside += usize::from(shard_refused(&us, &viewer, "s", 8 * MB));
            if relay.end_one().is_none() {
                break;
            }
            relay.turns(|_| mb * MB);
        }
        println!("shards beside {members} x {each} files of {mb} MB: of {looks} looks one of 8 MB refused at {one}, a download's four at {window}, to a viewer outside at {outside}");
        assert!(one <= 1 && outside == 0, "{members} x {each} x {mb} MB: a shard refused at {one} of {looks} looks, at {outside} to a viewer outside");
        assert!(window * 20 <= looks, "{members} x {each} x {mb} MB: a download's shards refused at {window} of {looks} looks");
    }
}

/// The room left for shards costs one asker with a big album no time: while anything waits
/// our socket is never idle, so the last file comes when the bytes are through.
#[test]
fn one_askers_big_album_takes_no_longer() {
    let _g = crate::node::resolver::test_lock();
    const BYTES_PER_SEC: f64 = 5e6 / 8.0;
    for (n, (files, bytes)) in [(40usize, 30 * 1024 * 1024u64), (40, DEFAULT_MAX_FILE_SIZE), (250, 400_000)].into_iter().enumerate() {
        let (us, bob) = (format!("fs-album-{n}"), format!("fs-album-{n}-bob"));
        let mut relay = Relay::new(&us, std::slice::from_ref(&bob));
        for f in 0..files {
            relay.ask(&bob, &format!("f{f}"), bytes);
        }
        // Running streams share the uplink evenly; one that ends is noticed a look later.
        let (mut secs, mut left, mut most) = (0.0, HashMap::<String, f64>::new(), 0);
        let mut send = |relay: &mut Relay, left: &mut HashMap<String, f64>, for_secs: Option<f64>| {
            for h in &relay.held {
                left.entry(h.1.clone()).or_insert(h.2 as f64);
            }
            most = most.max(relay.held.len());
            let rate = BYTES_PER_SEC / relay.held.len().max(1) as f64;
            let first = relay.held.iter().map(|h| left[&h.1]).fold(f64::MAX, f64::min);
            let step = for_secs.unwrap_or(first / rate);
            relay.held.retain(|h| {
                let rest = left.get_mut(&h.1).unwrap();
                *rest -= step * rate;
                *rest > 0.5
            });
            step
        };
        while !relay.held.is_empty() {
            secs += send(&mut relay, &mut left, None);
            secs += send(&mut relay, &mut left, Some(LOOK_EVERY.as_secs_f64()));
            relay.turns(|_| bytes);
        }
        let through = files as f64 * bytes as f64 / BYTES_PER_SEC;
        println!("one asker, {files} files of {bytes} bytes at 5 Mbit/s: {secs:.0} s, the bytes alone {through:.0} s, at most {most} at once");
        assert_eq!(left.len(), files, "not every file went");
        assert!(secs <= through * 1.03, "{files} files of {bytes} bytes took {secs:.0} s, their bytes {through:.0} s");
    }
}

/// A phone that loses its relay session several times during a big album still gets every
/// file, also when five losses hit the same files; a device that keeps coming back
/// afresh gets each a few times and then has to ask again.
#[test]
fn an_album_outlives_lost_sessions_but_not_endless_ones() {
    let _g = crate::node::resolver::test_lock();
    const BYTES: u64 = 30 * 1024 * 1024;
    let fresh_session = |relay: &mut Relay, bob: &str| {
        let us = relay.us.clone();
        crate::node::ws_stream_transfer::end_relay_streams_to(&us, bob);
        relay.held.retain_mut(|h| !h.3.any_ended());
        relay.waiting.take_back(&us);
        relay.turns(|_| BYTES);
    };
    // (sessions lost, files that end between two of them)
    for (n, (lost, between)) in [(5, 0), (5, 3), (9, 4)].into_iter().enumerate() {
        let bob = format!("fs-phone-{n}-bob");
        let mut relay = Relay::new(&format!("fs-phone-{n}"), std::slice::from_ref(&bob));
        for f in 0..40 {
            relay.ask(&bob, &format!("f{f}"), BYTES);
        }
        let mut arrived = HashSet::new();
        for _ in 0..lost {
            for _ in 0..between {
                arrived.extend(relay.end_one());
                relay.turns(|_| BYTES);
            }
            fresh_session(&mut relay, &bob);
        }
        while let Some(done) = relay.end_one() {
            arrived.insert(done);
            relay.turns(|_| BYTES);
        }
        assert_eq!(arrived.len(), 40, "of an album with {lost} sessions lost, {between} files apart");
    }

    let bob = "fs-loop-bob".to_string();
    let mut relay = Relay::new("fs-loop", std::slice::from_ref(&bob));
    for f in 0..8 {
        relay.ask(&bob, &format!("f{f}"), BYTES);
    }
    for _ in 0..50 {
        fresh_session(&mut relay, &bob);
    }
    let answers: usize = relay.starts.values().sum();
    println!("a device that came back afresh 50 times: 8 asks, {answers} answers begun");
    assert_eq!(answers, 8 * (1 + RETURNS_PER_ASK as usize), "answers for 8 asks");
    assert!(relay.held.is_empty() && relay.waiting.is_empty(), "it still gets files it no longer asks for");

    // Asked for again, a file has all its returns.
    assert_eq!(relay.ask(&bob, "f0", BYTES), FileAdmit::Start);
    for _ in 0..RETURNS_PER_ASK {
        fresh_session(&mut relay, &bob);
    }
    assert_eq!(relay.held.len(), 1, "an ask made anew pays for the last one");
}

/// Returns count over both lanes: a data channel its asker closes again and again brings a
/// file back no more often than a fresh relay session, and a new ask starts the count anew.
/// What is remembered of them is bounded.
#[test]
fn returns_are_counted_on_data_channels_too() {
    let _g = crate::node::resolver::test_lock();
    let (us, bob) = ("fs-flap-us", "fs-flap-bob");
    let (peers, here, free) = (set(&[bob]), rooms(&[bob]), WebrtcSends::new());
    let mut waiting = WaitingFileAsks::default();
    let answered = |w: &mut WaitingFileAsks| {
        w.look_again = None;
        let Some((_, f)) = w.next(us, &here, &peers, &free) else { return false };
        w.judge(us, bob, &f, "id", 1, &peers, &free) == FileAdmit::Start
    };
    let flaps = |w: &mut WaitingFileAsks| {
        let mut n = 0;
        loop {
            assert!(!w.dropped(us, bob, "f", "id", 1, false, &peers, &free), "SETUP its device is away");
            if !answered(w) {
                return n;
            }
            n += 1;
            assert!(n < 50, "a file comes back for ever");
        }
    };
    assert_eq!(waiting.judge(us, bob, "f", "id", 1, &peers, &free), FileAdmit::Start);
    assert_eq!(flaps(&mut waiting), RETURNS_PER_ASK as usize);
    assert_eq!(waiting.judge(us, bob, "f", "id", 1, &peers, &free), FileAdmit::Start);
    waiting.come_back(bob, "f", 1);
    assert_eq!(waiting.judge(us, bob, "f", "id", 1, &peers, &free), FileAdmit::Start, "SETUP asked again meanwhile");
    assert_eq!(flaps(&mut waiting), RETURNS_PER_ASK as usize, "an ask made while the file waited paid for the last one");

    for n in 0..RETURNS_KEPT + 5 {
        waiting.come_back(bob, &format!("m{n}"), 1);
    }
    assert_eq!(waiting.returns.len(), RETURNS_KEPT, "what is remembered of returns grows");
    let newest = format!("m{}", RETURNS_KEPT + 4);
    assert!(waiting.returns.iter().any(|(_, f, n)| *f == newest && *n == 1), "the newest was forgotten");
}

/// A file its asker's data channel dropped goes back to waiting, and leaves no temp, when
/// the relay has no place left for it or its asker is away. A shard and a push of ours are
/// no asks that wait here.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // the resolver is process-global
async fn a_dropped_answer_waits_for_a_relay_place() {
    use crate::node::ws_stream_transfer::{pause_relay_streams, relay_stream_rank};
    let _g = crate::node::resolver::test_lock();
    let dir = crate::test_tmp::tempdir().unwrap();
    let (us, bob) = ("fs-drop-us", "fs-drop-bob");
    let (db, pass) = (dir.path().join("m.db").to_string_lossy().into_owned(), "ab".repeat(32));
    let (event_tx, _events) = tokio::sync::mpsc::channel(8);
    let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
    let places = hold_relay_places(us, bob);
    // Held, so the push is still there to look at.
    pause_relay_streams(us, true);
    let mut waiting = WaitingFileAsks::default();
    for (id, rank, kind, asked) in [
        ("asked", RelayRank::Member, StreamKind::File, true),
        ("shard", RelayRank::Member, StreamKind::Shard { shard_index: 0 }, false),
        ("push", RelayRank::Own, StreamKind::File, false),
    ] {
        let path = dir.path().join(id);
        std::fs::write(&path, b"x").unwrap();
        let mut sent = send(bob, 1, rank, kind);
        (sent.path, sent.asked_file) = (path.clone(), asked.then(|| format!("file-{id}")));
        let mut sends = WebrtcSends::from([(id.to_string(), sent)]);
        crate::node::file_handler::handle_webrtc_transfer_failed(
            id.into(), bob.into(), "closed".into(), us, &mut set(&[bob]), &mut sends,
            &mut HashMap::new(), &mut Default::default(), &ws_tx, &rooms(&[bob]), &event_tx, &mut waiting, &HashMap::new(), us, &db, &pass,
        )
        .await;
        assert!(sends.is_empty() && !path.exists(), "{id} outlived its data channel");
        assert_eq!(relay_stream_rank(us, id).is_some(), id == "push", "{id} on the relay");
    }
    let held: Vec<_> = waiting.asks.iter().map(|w| (w.asker.as_str(), w.file_id.as_str(), w.len)).collect();
    assert_eq!(held, [(bob, "file-asked", 1)]);
    crate::node::ws_stream_transfer::end_relay_streams_to(us, bob);
    drop(places);

    // Its card cannot be read: it neither goes on nor waits.
    let path = dir.path().join("unread");
    std::fs::write(&path, b"x").unwrap();
    let mut sent = send(bob, 1, RelayRank::Member, StreamKind::File);
    (sent.path, sent.asked_file) = (path.clone(), Some("file-unread".into()));
    let folder = dir.path().to_string_lossy().into_owned();
    let mut waiting = WaitingFileAsks::default();
    crate::node::file_handler::handle_webrtc_transfer_failed(
        "unread".into(), bob.into(), "closed".into(), us, &mut set(&[bob]), &mut WebrtcSends::from([("unread".to_string(), sent)]),
        &mut HashMap::new(), &mut Default::default(), &ws_tx, &rooms(&[bob]), &event_tx, &mut waiting, &HashMap::new(), us, &folder, &pass,
    )
    .await;
    assert!(waiting.is_empty() && relay_stream_rank(us, "unread").is_none() && !path.exists());

    // With room it goes on over the relay, and cut short there it still waits again.
    let path = dir.path().join("on");
    std::fs::write(&path, b"x").unwrap();
    let mut sent = send(bob, 1, RelayRank::Member, StreamKind::File);
    (sent.path, sent.asked_file) = (path, Some("file-on".into()));
    let mut waiting = WaitingFileAsks::default();
    crate::node::file_handler::handle_webrtc_transfer_failed(
        "on".into(), bob.into(), "closed".into(), us, &mut set(&[bob]), &mut WebrtcSends::from([("on".to_string(), sent)]),
        &mut HashMap::new(), &mut Default::default(), &ws_tx, &rooms(&[bob]), &event_tx, &mut waiting, &HashMap::new(), us, &db, &pass,
    )
    .await;
    assert!(waiting.is_empty() && relay_stream_rank(us, "on").is_some(), "it waits though there is room");
    assert_eq!(crate::node::ws_stream_transfer::end_relay_streams_to(us, bob), 1);
    waiting.take_back(us);
    assert_eq!(waiting.asks.front().map(|w| w.file_id.as_str()), Some("file-on"), "an answer cut short on its second lane was lost");
    pause_relay_streams(us, false);

    let mut waiting = WaitingFileAsks::default();
    let (none, sends) = (HashSet::new(), WebrtcSends::new());
    assert!(!waiting.dropped(us, bob, "f", "id", 1, false, &none, &sends), "sent to a device that is away");
    assert_eq!(waiting.asks.len(), 1, "a file of a device that is away was lost");
    assert!(waiting.dropped(us, bob, "g", "id-g", 1, true, &none, &sends), "there is room and the device is here");
    assert_eq!(waiting.asks.len(), 1);
}

/// Every answer to a `FileRequest` is judged before its file is read, and the waiting ones
/// come back through the same arm, gates included.
#[test]
fn every_file_answer_is_judged() {
    let swarm = include_str!("../swarm.rs").replace("\r\n", "\n");
    let arm = &swarm[swarm.find("HavenMessage::FileRequest { file_id, chunks, offset: _ } => {").expect("the arm")..];
    let arm = &arm[..arm.find("HavenMessage::FileUnavailable { file_id, reason } => {").expect("its end")];
    let judged = arm.find("vault_shard_asks.files.judge(").expect("a file leaves unjudged");
    for gate in ["blocklist::is_blocked(peer_str)", "relay_denial::denied", "if !requester_is_member", "if let Some(reason) = unservable"] {
        assert!(arm.find(gate).unwrap_or_else(|| panic!("the arm lost {gate}")) < judged, "a file waits before {gate}");
    }
    assert!(judged < arm.find("servable_file_bytes(").expect("the read"));
}
