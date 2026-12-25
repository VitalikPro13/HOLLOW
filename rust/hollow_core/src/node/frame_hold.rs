//! A sender's broadcasts past its bucket, waiting for their turn: a burst of posts costs a
//! receiver a little memory and some seconds, where dropping it had every member of the
//! server ask the sender for the same posts again. Nothing here is opened or judged: a
//! frame is, when its turn comes, as if the relay had only just brought it.

use std::collections::{BTreeSet, HashMap, VecDeque};

/// Frames and bytes one person's devices may have waiting, together.
const MAX_FRAMES: usize = 1_024;
const MAX_BYTES: usize = 2 << 20;
/// Bytes waiting over everybody.
const MAX_ALL: usize = if cfg!(any(target_os = "android", target_os = "ios")) { 4 << 20 } else { 16 << 20 };
/// What a waiting frame weighs besides its own bytes.
const OVERHEAD: usize = 128;

/// One relay frame of a peer, as it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeerFrame {
    pub(crate) room: String,
    pub(crate) from: String,
    /// The topic of a topic frame, as the relay names it.
    pub(crate) topic: Option<String>,
    pub(crate) data: Vec<u8>,
    /// Addressed to us alone.
    pub(crate) direct: bool,
}

impl PeerFrame {
    fn weight(&self) -> usize {
        OVERHEAD + self.data.len() + self.room.len() + self.from.len() + self.topic.as_ref().map_or(0, String::len)
    }
}

/// Frames a test lets one person have waiting, in every node of this process.
#[cfg(test)]
static TEST_FRAMES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MAX_FRAMES);

#[cfg(test)]
#[must_use]
pub(crate) struct HoldAtMost;

/// TEST-ONLY: at most `frames` of one person wait until the guard drops, so a harness burst
/// of ordinary size overflows.
#[cfg(test)]
pub(crate) fn hold_at_most(frames: usize) -> HoldAtMost {
    TEST_FRAMES.store(frames, std::sync::atomic::Ordering::Relaxed);
    HoldAtMost
}

#[cfg(test)]
impl Drop for HoldAtMost {
    fn drop(&mut self) {
        TEST_FRAMES.store(MAX_FRAMES, std::sync::atomic::Ordering::Relaxed);
    }
}

fn max_frames() -> usize {
    #[cfg(test)]
    {
        TEST_FRAMES.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        MAX_FRAMES
    }
}

struct Queue {
    person: String,
    /// With the number each came under.
    frames: VecDeque<(u64, PeerFrame)>,
    bytes: usize,
}

#[derive(Default)]
struct Person {
    frames: usize,
    bytes: usize,
    /// Of `frames`, those of a topic.
    posts: usize,
    /// Lost a topic frame, so keeps no more of them until none waits: the posts it loses are
    /// one stretch, and a repair that starts at the first lost one misses none. Room frames
    /// (MLS commits) go on while there is room: no repair asks for those.
    closed: bool,
}

#[derive(Default)]
pub(crate) struct FrameHold {
    /// By sender device.
    queues: HashMap<String, Queue>,
    people: HashMap<String, Person>,
    bytes: usize,
    /// The devices with frames waiting, the one served longest ago first.
    turns: VecDeque<String>,
    /// The number the last frame came under.
    came: u64,
    /// (room, topic) -> the numbers of its waiting frames.
    topics: HashMap<(String, String), BTreeSet<u64>>,
}

impl FrameHold {
    /// The number of `topic`'s newest waiting frame, if any waits.
    pub(crate) fn newest_of(&self, room: &str, topic: &str) -> Option<u64> {
        self.waiting_in(room, topic)?.last().copied()
    }

    /// Whether a frame of `topic` that came under `number` or before still waits.
    pub(crate) fn waits_up_to(&self, room: &str, topic: &str, number: u64) -> bool {
        self.waiting_in(room, topic).and_then(BTreeSet::first).is_some_and(|oldest| *oldest <= number)
    }

    fn waiting_in(&self, room: &str, topic: &str) -> Option<&BTreeSet<u64>> {
        if self.topics.is_empty() {
            return None;
        }
        self.topics.get(&(room.to_string(), topic.to_string()))
    }

    /// Whether frames of `device` wait: its next one waits behind them.
    pub(crate) fn has(&self, device: &str) -> bool {
        self.queues.contains_key(device)
    }

    /// The device whose turn is next.
    pub(crate) fn front(&self) -> Option<&str> {
        self.turns.front().map(String::as_str)
    }

    /// Queue a frame of `person`'s device. Returns the frames this lost: this one past the
    /// person's own bounds, the newest of whoever holds the most past everybody's.
    pub(crate) fn push(&mut self, frame: PeerFrame, person: &str) -> Vec<PeerFrame> {
        let weight = frame.weight();
        let post = frame.topic.is_some();
        if let Some(p) = self.people.get_mut(person)
            && ((p.closed && post) || p.frames >= max_frames() || p.bytes + weight > MAX_BYTES)
        {
            p.closed |= post;
            return vec![frame];
        }
        if weight > MAX_BYTES || max_frames() == 0 {
            return vec![frame];
        }
        let p = self.people.entry(person.to_string()).or_default();
        (p.frames, p.bytes, self.bytes) = (p.frames + 1, p.bytes + weight, self.bytes + weight);
        p.posts += usize::from(post);
        self.came += 1;
        if let Some(topic) = &frame.topic {
            self.topics.entry((frame.room.clone(), topic.clone())).or_default().insert(self.came);
        }
        let device = frame.from.clone();
        let queue = self.queues.entry(device.clone()).or_insert_with(|| {
            self.turns.push_back(device);
            Queue { person: person.to_string(), frames: VecDeque::new(), bytes: 0 }
        });
        queue.bytes += weight;
        queue.frames.push_back((self.came, frame));
        let mut lost = Vec::new();
        while self.bytes > MAX_ALL {
            let Some(gone) = self.lose_newest_of_heaviest() else { break };
            lost.push(gone);
        }
        lost
    }

    fn lose_newest_of_heaviest(&mut self) -> Option<PeerFrame> {
        let heaviest = self.people.iter().max_by_key(|(_, p)| p.bytes).map(|(name, _)| name.clone())?;
        let device = self.queues.iter().filter(|(_, q)| q.person == heaviest).max_by_key(|(_, q)| q.bytes).map(|(d, _)| d.clone())?;
        let (number, frame) = self.queues.get_mut(&device)?.frames.pop_back()?;
        self.people.get_mut(&heaviest)?.closed |= frame.topic.is_some();
        self.took(&device, number, &frame);
        Some(frame)
    }

    /// `device`'s oldest waiting frame; the device goes behind the others.
    pub(crate) fn pop(&mut self, device: &str) -> Option<PeerFrame> {
        let (number, frame) = self.queues.get_mut(device)?.frames.pop_front()?;
        self.took(device, number, &frame);
        if let Some(at) = self.turns.iter().position(|d| d == device)
            && let Some(d) = self.turns.remove(at)
        {
            self.turns.push_back(d);
        }
        Some(frame)
    }

    /// Settle the books after `frame` left `device`'s queue.
    fn took(&mut self, device: &str, number: u64, frame: &PeerFrame) {
        let weight = frame.weight();
        self.bytes -= weight;
        if let Some(topic) = &frame.topic {
            let key = (frame.room.clone(), topic.clone());
            if let Some(waiting) = self.topics.get_mut(&key) {
                waiting.remove(&number);
                if waiting.is_empty() {
                    self.topics.remove(&key);
                }
            }
        }
        let Some(queue) = self.queues.get_mut(device) else { return };
        queue.bytes -= weight;
        if let Some(p) = self.people.get_mut(&queue.person) {
            (p.frames, p.bytes) = (p.frames - 1, p.bytes - weight);
            p.posts -= usize::from(frame.topic.is_some());
            p.closed &= p.posts > 0;
            if p.frames == 0 {
                self.people.remove(&queue.person);
            }
        }
        if queue.frames.is_empty() {
            self.queues.remove(device);
            self.turns.retain(|d| d != device);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(from: &str, n: usize, bytes: usize) -> PeerFrame {
        let mut data = n.to_be_bytes().to_vec();
        data.resize(bytes.max(8), 0);
        PeerFrame { room: "s".into(), from: from.into(), topic: Some("c".into()), data, direct: false }
    }

    fn number(f: &PeerFrame) -> usize {
        usize::from_be_bytes(f.data[..8].try_into().unwrap())
    }

    /// Every count the hold keeps agrees with what it holds.
    fn books(h: &FrameHold) -> (usize, usize) {
        let all: Vec<&PeerFrame> = h.queues.values().flat_map(|q| &q.frames).map(|(_, f)| f).collect();
        let bytes: usize = all.iter().map(|f| f.weight()).sum();
        assert_eq!(h.bytes, bytes);
        assert_eq!(h.people.values().map(|p| p.bytes).sum::<usize>(), bytes);
        assert_eq!(h.people.values().map(|p| p.frames).sum::<usize>(), all.len());
        assert_eq!(h.queues.values().map(|q| q.bytes).sum::<usize>(), bytes);
        let posts = all.iter().filter(|f| f.topic.is_some()).count();
        assert_eq!(h.people.values().map(|p| p.posts).sum::<usize>(), posts);
        assert_eq!(h.topics.values().map(BTreeSet::len).sum::<usize>(), posts);
        assert!(h.topics.values().all(|waiting| !waiting.is_empty()), "an empty topic is remembered");
        assert_eq!((h.turns.len(), h.queues.values().any(|q| q.frames.is_empty())), (h.queues.len(), false));
        (all.len(), bytes)
    }

    #[test]
    fn frames_leave_in_order_and_devices_take_turns() {
        let mut h = FrameHold::default();
        for n in 0..3 {
            assert!(h.push(frame("a", n, 10), "a").is_empty());
        }
        h.push(frame("b", 7, 10), "b");
        let mut out = Vec::new();
        while let Some(device) = h.front().map(str::to_string) {
            let f = h.pop(&device).unwrap();
            out.push((f.from.clone(), number(&f)));
        }
        let want = [("a", 0), ("b", 7), ("a", 1), ("a", 2)].map(|(d, n)| (d.to_string(), n));
        assert_eq!(out, want);
        assert_eq!(books(&h), (0, 0));
        assert!(!h.has("a") && h.people.is_empty(), "an empty queue is remembered");
    }

    #[test]
    fn one_person_holds_so_much_and_loses_one_stretch() {
        let mut h = FrameHold::default();
        // Two devices share one person's bound.
        let mut lost = Vec::new();
        for n in 0..MAX_FRAMES + 10 {
            lost.extend(h.push(frame(if n % 2 == 0 { "a1" } else { "a2" }, n, 10), "a"));
        }
        assert_eq!(books(&h).0, MAX_FRAMES);
        assert_eq!(lost.iter().map(number).collect::<Vec<_>>(), (MAX_FRAMES..MAX_FRAMES + 10).collect::<Vec<_>>());
        // Room again is no reason to take more: a later post kept past a lost one would hide the loss.
        for _ in 0..500 {
            h.pop("a1");
        }
        assert_eq!(h.push(frame("a1", 9_999, 10), "a").len(), 1, "a frame was kept behind a lost one");
        assert!(h.push(frame("b", 1, 10), "b").is_empty(), "another person pays for it");
        while h.pop("a1").is_some() || h.pop("a2").is_some() {}
        assert!(h.push(frame("a1", 1, 10), "a").is_empty(), "an emptied queue stays closed");
        books(&h);
        // By bytes as by count, and a frame past the whole bound never waits.
        let mut h = FrameHold::default();
        let kept = (0..100).filter(|n| h.push(frame("a", *n, 100_000), "a").is_empty()).count();
        assert_eq!(kept, MAX_BYTES / (100_000 + OVERHEAD + 3));
        assert!(books(&h).1 <= MAX_BYTES);
        assert_eq!(h.push(frame("c", 1, MAX_BYTES), "c").len(), 1);
    }

    /// After a loss the posts wait for none of theirs to be left, and commits go on: nothing
    /// asks for those again.
    #[test]
    fn a_loss_keeps_out_posts_and_no_room_frame() {
        let room = |n: usize| PeerFrame { topic: None, ..frame("a", n, 10) };
        let mut h = FrameHold::default();
        for n in 0..MAX_FRAMES {
            h.push(frame("a", n, 10), "a");
        }
        assert_eq!(h.push(room(1), "a").len(), 1, "past the whole bound a room frame goes too");
        assert_eq!(h.push(frame("a", 2_000, 10), "a").len(), 1);
        for _ in 0..10 {
            h.pop("a");
        }
        assert!(h.push(room(3_000), "a").is_empty(), "a commit was lost though there was room");
        assert_eq!(h.push(frame("a", 2_001, 10), "a").len(), 1, "a post was kept behind a lost one");
        books(&h);
        for _ in 10..MAX_FRAMES {
            h.pop("a");
        }
        assert_eq!(h.front(), Some("a"), "SETUP the commit has left too");
        assert!(h.push(frame("a", 2_002, 10), "a").is_empty(), "posts stay out though none of the kept ones waits");
        // A room frame lost for want of room keeps out no post.
        let mut h = FrameHold::default();
        for n in 0..=MAX_FRAMES {
            h.push(room(n), "a");
        }
        h.pop("a");
        assert!(h.push(frame("a", 1, 10), "a").is_empty(), "a lost room frame closed the queue to posts");
        books(&h);
    }

    #[test]
    fn a_topic_is_waited_for_up_to_a_frame() {
        let mut h = FrameHold::default();
        assert_eq!(h.newest_of("s", "c"), None);
        h.push(frame("a", 0, 10), "a");
        h.push(frame("b", 1, 10), "b");
        let behind = h.newest_of("s", "c").unwrap();
        h.push(frame("a", 2, 10), "a");
        assert_eq!((h.newest_of("s", "other"), h.newest_of("r", "c")), (None, None));
        h.pop("a");
        assert!(h.waits_up_to("s", "c", behind), "another device's frame was forgotten");
        h.pop("b");
        assert!(!h.waits_up_to("s", "c", behind), "a frame that came later is waited for");
        assert!(h.newest_of("s", "c").is_some());
        books(&h);
    }

    /// Whatever a crowd sends, the whole stays inside its bound and a lighter person keeps
    /// every frame.
    #[test]
    fn a_full_hold_takes_from_the_heaviest_person() {
        let mut h = FrameHold::default();
        for n in 0..20 {
            assert!(h.push(frame("honest", n, 1_000), "honest").is_empty());
        }
        let mut lost: Vec<PeerFrame> = Vec::new();
        for n in 0..500 {
            for person in 0..12 {
                lost.extend(h.push(frame(&format!("crowd{person}/{}", n % 3), n, 30_000), &format!("crowd{person}")));
                assert!(h.bytes <= MAX_ALL, "{} bytes wait", h.bytes);
            }
        }
        books(&h);
        assert!(h.bytes > MAX_ALL / 2, "SETUP the crowd never filled the hold");
        for q in h.queues.values().filter(|q| q.person != "honest") {
            let kept: Vec<usize> = q.frames.iter().map(|(_, f)| number(f)).collect();
            assert!(kept.windows(2).all(|two| two[1] == two[0] + 3) && kept[0] < 3, "other than its newest went: {kept:?}");
        }
        assert!(!lost.is_empty() && lost.iter().all(|f| f.from.starts_with("crowd")), "a crowd pushed another person's frames out");
        for n in 20..40 {
            let lost = h.push(frame("honest", n, 1_000), "honest");
            assert!(lost.iter().all(|f| f.from != "honest"), "a full hold took nothing more from a light person");
        }
        let mut kept = Vec::new();
        while let Some(f) = h.pop("honest") {
            kept.push(number(&f));
        }
        assert_eq!(kept, (0..40).collect::<Vec<_>>());
    }

    #[test]
    fn a_flood_of_empty_frames_is_weighed_too() {
        let mut h = FrameHold::default();
        for person in 0..40 {
            for n in 0..MAX_FRAMES {
                h.push(PeerFrame { data: Vec::new(), ..frame(&format!("p{person}"), n, 8) }, &format!("p{person}"));
            }
        }
        let (frames, bytes) = books(&h);
        assert!(frames <= MAX_ALL / OVERHEAD && bytes <= MAX_ALL && bytes >= frames * OVERHEAD);
    }
}
