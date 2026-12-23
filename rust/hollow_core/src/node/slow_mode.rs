//! Slow mode: one post per window and member in a channel, and an album is one post.
//!
//! The sender, every live transport and the push fetch judge a post here. History from
//! sync never is: it may predate the setting.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::crdt::server_state::ServerState;
use crate::storage::MessageStore;

/// Most files the app puts in one album (Dart `kMaxAlbumItems`; a Dart test compares them).
const MAX_ALBUM_PARTS: usize = 10;

/// How far apart the stamps of one album's files may lie. The app sends them one after
/// another, each behind a poster (10 s), a vault upload (60 s) and a read (15 s) at most,
/// so the last of ten leaves under 13 minutes after the first.
const ALBUM_SPAN_MS: i64 = 15 * 60 * 1000;

/// One post as slow mode sees it.
pub(crate) struct Post<'a> {
    pub mid: Option<&'a str>,
    /// Signed by the author, never checked against a clock here.
    pub ts: i64,
    /// From [`album_of`].
    pub album: Option<&'a str>,
}

/// The album a post is a file of. A text is part of none, whatever album it names.
pub(crate) fn album_of<'a>(file_id: Option<&str>, album: Option<&'a str>) -> Option<&'a str> {
    album.filter(|a| !a.is_empty() && file_id.is_some_and(|f| !f.is_empty()))
}

/// The slow-mode window in ms that `sender` is held to in `cid`, if any.
pub(crate) fn window_ms(state: &ServerState, sender: &str, cid: &str) -> Option<i64> {
    let slow = state.channel_slow_mode(cid);
    (slow > 0 && !state.bypasses_slow_mode(sender)).then_some(i64::from(slow) * 1000)
}

#[derive(Debug, PartialEq)]
enum Verdict {
    /// Another file of an album its author already began.
    Part,
    /// A new post, with no other begun inside the window before it.
    Opens,
    /// A new post inside the window of the one that began at this stamp.
    TooSoon(i64),
}

/// One author's posts in a channel, oldest first, with each one's [`album_of`].
struct Posts<'a> {
    rows: &'a [(i64, Option<String>)],
    albums: HashMap<&'a str, Vec<i64>>,
}

impl<'a> Posts<'a> {
    fn new(rows: &'a [(i64, Option<String>)]) -> Self {
        let mut albums: HashMap<&str, Vec<i64>> = HashMap::new();
        for (at, album) in rows {
            if let Some(album) = album {
                albums.entry(album).or_default().push(*at);
            }
        }
        Self { rows, albums }
    }

    /// The first stamp of the album around `ts`, or `None` when the files near it are too
    /// many or too spread to be one post. Twice the span is looked at on both sides:
    /// with one span, files spaced just under it would chain without end.
    fn began(&self, album: &str, ts: i64, joining: usize) -> Option<i64> {
        let all = self.albums.get(album)?;
        let from = all.partition_point(|at| *at < ts.saturating_sub(2 * ALBUM_SPAN_MS));
        let to = all.partition_point(|at| *at <= ts.saturating_add(2 * ALBUM_SPAN_MS));
        let near = &all[from..to];
        let (first, last) = (ts.min(*near.first()?), ts.max(*near.last()?));
        (near.len() + joining <= MAX_ALBUM_PARTS && last.saturating_sub(first) <= ALBUM_SPAN_MS).then_some(first)
    }

    /// Judges a post that is not among the rows against those begun before `until`.
    fn judge(&self, post: &Post, window_ms: i64, until: i64) -> Verdict {
        if post.album.is_some_and(|a| self.began(a, post.ts, 1).is_some()) {
            return Verdict::Part;
        }
        let later_part = |at: i64, album: Option<&str>| album.and_then(|a| self.began(a, at, 0)).is_some_and(|first| first < at);
        self.rows
            .iter()
            .filter(|(at, album)| *at > post.ts.saturating_sub(window_ms) && *at < until && !later_part(*at, album.as_deref()))
            .map(|(at, _)| *at)
            .max()
            .map_or(Verdict::Opens, Verdict::TooSoon)
    }
}

/// Judges `post` by the posts of `sender` (a MASTER) this device holds, whichever of an
/// album's files came first.
fn judge_stored(store: &MessageStore, sid: &str, cid: &str, sender: &str, post: &Post, window_ms: i64, until: i64) -> Result<Verdict, String> {
    let reach = 2 * ALBUM_SPAN_MS;
    let from = post.ts.saturating_sub(window_ms + reach);
    let rows = store.channel_posts_between(sid, cid, sender, from, post.ts.saturating_add(reach), post.mid)?;
    Ok(Posts::new(&rows).judge(post, window_ms, until))
}

/// [`judge_stored`] on the blocking pool; `None` when the store cannot be read.
#[allow(clippy::too_many_arguments)]
async fn judge_off_loop(
    sid: &str,
    cid: &str,
    sender: &str,
    post: &Post<'_>,
    window_ms: i64,
    until: i64,
    db_path: &str,
    db_passphrase: &str,
) -> Option<Verdict> {
    let [sid, cid, sender, path, pass] = [sid, cid, sender, db_path, db_passphrase].map(str::to_owned);
    let (mid, ts, album) = (post.mid.map(str::to_owned), post.ts, post.album.map(str::to_owned));
    tokio::task::spawn_blocking(move || {
        let store = MessageStore::lease(&path, &pass).ok()?;
        let post = Post { mid: mid.as_deref(), ts, album: album.as_deref() };
        judge_stored(&store, &sid, &cid, &sender, &post, window_ms, until).ok()
    })
    .await
    .ok()
    .flatten()
}

/// Whether a post the push fetch read breaks the window of `window_ms`, by what this
/// device holds alone: a wake has no clock to go by. An unreadable store lets it through.
pub(crate) fn pushed_too_soon(store: &MessageStore, sid: &str, cid: &str, sender: &str, post: &Post, window_ms: i64) -> bool {
    matches!(judge_stored(store, sid, cid, sender, post, window_ms, post.ts), Ok(Verdict::TooSoon(_)))
}

/// (server, channel, sender master).
type Seat = (String, String, String);

/// Slow mode by our own clock, for FRESH posts: those dated inside the window. An older
/// one is a replay (relay ring, reconnect) and is judged by its signed `ts` against stored
/// history alone; it lands up in history where it is dated, not at the bottom.
#[derive(Default)]
pub(crate) struct SlowModeClock {
    /// When each sender's last fresh post reached us, with its message id so a second
    /// copy of the same post is not a violation.
    last: HashMap<Seat, (Instant, Option<String>)>,
    /// The albums those posts began, dropped once their span is over: at most one a window.
    albums: HashMap<Seat, Vec<OpenAlbum>>,
}

struct OpenAlbum {
    began: Instant,
    id: String,
    /// The files let in. Counted here too, since the author picks the stamps that
    /// [`Posts`] counts by.
    mids: Vec<String>,
}

impl SlowModeClock {
    /// Whether `post` comes inside the window of another post by our clock.
    fn waiting(&self, seat: &Seat, post: &Post, window_ms: i64, now: Instant) -> bool {
        self.last.get(seat).is_some_and(|(at, mid)| {
            now.duration_since(*at) < Duration::from_millis(window_ms.unsigned_abs()) && (post.mid.is_none() || mid.as_deref() != post.mid)
        })
    }

    /// Whether `post` is one of the ten files of an album our clock let begin. An album
    /// begun by an old stamp is not one: its files dated now would be free posts.
    fn takes_in(&mut self, seat: &Seat, post: &Post, now: Instant) -> bool {
        let open = self.albums.get_mut(seat).into_iter().flatten().find(|a| a.live(now) && Some(a.id.as_str()) == post.album);
        let (Some(open), Some(mid)) = (open, post.mid) else { return false };
        let held = open.mids.iter().any(|m| m == mid);
        if !held && open.mids.len() < MAX_ALBUM_PARTS {
            open.mids.push(mid.to_owned());
            return true;
        }
        held
    }

    /// Starts the wait, and the album when `post` is a file of one.
    fn begin(&mut self, seat: Seat, post: &Post, now: Instant) {
        self.albums.retain(|_, open| {
            open.retain(|a| a.live(now));
            !open.is_empty()
        });
        if let Some(id) = post.album {
            let open = self.albums.entry(seat.clone()).or_default();
            open.retain(|a| a.id != id);
            open.push(OpenAlbum { began: now, id: id.to_owned(), mids: post.mid.map(str::to_owned).into_iter().collect() });
        }
        self.last.insert(seat, (now, post.mid.map(str::to_owned)));
    }
}

impl OpenAlbum {
    fn live(&self, now: Instant) -> bool {
        now.duration_since(self.began) <= Duration::from_millis(ALBUM_SPAN_MS.unsigned_abs())
    }
}

/// Why one LIVE post by `sender` (a MASTER) breaks slow mode, or `None`. The wait runs
/// from the first file of an album to arrive. After a restart of ours in the middle of
/// one it runs from the next file, so a post at the very end of the sender's own wait can
/// be dropped here; catch-up brings it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn live_refusal(
    state: &ServerState,
    clock: &mut SlowModeClock,
    sender: &str,
    sid: &str,
    cid: &str,
    post: &Post<'_>,
    now_ms: i64,
    db_path: &str,
    db_passphrase: &str,
) -> Option<&'static str> {
    const BY_OUR_CLOCK: &str = "slow-mode violation (by our clock)";
    let window = window_ms(state, sender, cid)?;
    let seat = (sid.to_string(), cid.to_string(), sender.to_string());
    let fresh = post.ts >= now_ms - window;
    let waiting = fresh && clock.waiting(&seat, post, window, Instant::now());
    // Only an album's file needs the store to tell whether it is a new post.
    if waiting && post.album.is_none() {
        return Some(BY_OUR_CLOCK);
    }
    match judge_off_loop(sid, cid, sender, post, window, post.ts, db_path, db_passphrase).await {
        Some(Verdict::Part) if clock.takes_in(&seat, post, Instant::now()) => return None,
        Some(Verdict::TooSoon(_)) => return Some("slow-mode violation"),
        _ if waiting => return Some(BY_OUR_CLOCK),
        _ => {}
    }
    if fresh {
        clock.begin(seat, post, Instant::now());
    }
    None
}

/// The error for a post of ours that slow mode holds back, a file with its [`album_of`].
/// An unreadable store lets it through.
pub(crate) async fn send_refusal(
    state: &ServerState,
    us: &str,
    sid: &str,
    cid: &str,
    album: Option<&str>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<String> {
    let window = window_ms(state, us, cid)?;
    let now = super::types::now_ms();
    let post = Post { mid: None, ts: now, album };
    // Our stamps can run ahead of our clock (`chat_clock`), so a post of ours dated later
    // than now counts too.
    let Some(Verdict::TooSoon(began)) = judge_off_loop(sid, cid, us, &post, window, i64::MAX, db_path, db_passphrase).await else {
        return None;
    };
    let wait_s = (began + window - now + 999) / 1000;
    Some(format!("Slow mode is on. Wait {wait_s}s before sending again"))
}

/// The albums this device is sending: id, and when its first file passed the gate. A photo
/// is stored only after its conversion, so the store alone can miss an album under way
/// and hold back the rest of it.
#[derive(Default)]
pub(crate) struct OwnAlbums(HashMap<String, i64>);

/// [`send_refusal`] for a file, never refusing one of an album already under way.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn file_send_refusal(
    own_albums: &mut OwnAlbums,
    state: &ServerState,
    us: &str,
    sid: &str,
    cid: &str,
    album: Option<&str>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<String> {
    let now = super::types::now_ms();
    own_albums.0.retain(|_, began| now - *began <= ALBUM_SPAN_MS);
    if album.is_some_and(|a| own_albums.0.contains_key(a)) {
        return None;
    }
    let refusal = send_refusal(state, us, sid, cid, album, db_path, db_passphrase).await;
    if refusal.is_none()
        && let Some(album) = album
    {
        own_albums.0.insert(album.to_owned(), now);
    }
    refusal
}

#[cfg(test)]
mod tests {
    use super::super::crypto_handler::{sign_message_versioned, SignedExtras};
    use super::super::message_ops::handle_envelope_channel_message;
    use super::*;
    use crate::crdt::operations::CrdtPayload;
    use crate::identity::native_identity::NativeKeypair;

    const SID: &str = "srv-slow";
    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    /// A slow-mode channel as one member's device keeps it.
    struct Room {
        _tmp: crate::test_tmp::TestDir,
        path: String,
        pass: String,
        state: ServerState,
        clock: SlowModeClock,
        us: NativeKeypair,
        ann: NativeKeypair,
        bob: NativeKeypair,
    }

    impl Room {
        fn new(seconds: u32) -> Self {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let path = tmp.path().join("live.db").to_string_lossy().into_owned();
            let kp = |tag: u8| NativeKeypair::from_secret_bytes(&[tag; 32]);
            let (us, ann, bob) = (kp(221), kp(222), kp(223));
            let (mut state, _owner) = crate::crdt::testkeys::owned_state(SID, "S", 220);
            let member = |k: &NativeKeypair| CrdtPayload::MemberAdded { peer_id: k.peer_id(), display_name: "m".into(), follow: None, ask: None };
            for op in [
                member(&us), member(&ann), member(&bob),
                CrdtPayload::ChannelAdded { channel_id: "general".into(), name: "general".into(), category: None, channel_type: "text".into() },
                CrdtPayload::ChannelSlowModeChanged { channel_id: "general".into(), seconds },
            ] {
                let op = state.create_op(op);
                state.apply_op(&op).unwrap();
            }
            Self { _tmp: tmp, path, pass: "ab".repeat(32), state, clock: SlowModeClock::default(), us, ann, bob }
        }

        /// Hands in one live post as every transport does: whether it was taken in, a
        /// second copy included.
        async fn live(&mut self, by: u8, mid: &str, ts: i64, file: Option<&str>, album: Option<&str>) -> bool {
            use base64::Engine;
            let who = if by == 0 { self.ann.clone() } else { self.bob.clone() };
            let (id, pk) = (who.peer_id(), base64::engine::general_purpose::STANDARD.encode(who.public_key_protobuf()));
            let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), file_id: file, album, ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&who, &pk, "ch", &format!("{SID}:general"), &id, ts, &extras, mid);
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            handle_envelope_channel_message(
                &tx, &self.us, Some(&self.state), &mut self.clock, &self.us.peer_id(), id, SID.into(), "general".into(),
                mid.into(), ts, sig, pk, Some(mid.into()), None, file.map(Into::into), None, Some(ts * 1000), album.map(Into::into), None,
                Default::default(), &self.path, &self.pass,
            ).await;
            rx.try_recv().is_ok()
        }

        /// A file post of Ann's in `album`.
        async fn part(&mut self, mid: &str, ts: i64, album: &str) -> bool {
            self.live(0, mid, ts, Some(&format!("f{mid}")), Some(album)).await
        }

        async fn text(&mut self, mid: &str, ts: i64) -> bool {
            self.live(0, mid, ts, None, None).await
        }
    }

    fn now() -> i64 {
        crate::node::types::now_ms()
    }

    /// The parts land in any order, and the wait runs from the first of them.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_album_lands_as_one_post_in_any_order() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(300);
        let t = now() - 5_000;
        assert!(r.part("p2", t + 20, A).await, "a later part that comes first");
        assert!(r.part("p1", t, A).await, "the first part, coming late");
        assert!(r.part("p3", t + 4_000, A).await);
        assert!(r.part("p2", t + 20, A).await, "a second copy of a part");
        assert!(!r.text("after", t + 4_500).await, "a post right behind an album");
        assert!(!r.part("other", t + 4_600, B).await, "a second album inside the wait");
    }

    /// One album is ten files at most, and an album of another begins its own wait.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_album_stops_at_ten_files() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(300);
        let t = now() - 5_000;
        for i in 0..10 {
            assert!(r.part(&format!("p{i}"), t + i, A).await, "file {i} of ten");
        }
        assert!(!r.part("p10", t + 10, A).await, "an eleventh file passed as part of the album");
        assert!(r.part("p5", t + 5, A).await, "a second copy of a file of a full album");
        assert!(r.live(1, "bobs", t + 11, Some("fb"), Some(A)).await, "the cap of one member's album fell on another's");
    }

    /// A text is a post of its own whatever album it names, and a file joins no album
    /// that only texts name.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_text_is_no_part_of_an_album() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(300);
        let t = now() - 5_000;
        assert!(r.live(0, "t0", t, None, Some(A)).await);
        assert!(!r.part("p1", t + 10, A).await, "a file joined a text");
        assert!(r.live(1, "b1", t, Some("fb1"), Some(B)).await);
        assert!(!r.live(1, "b2", t + 10, None, Some(B)).await, "a text rode in on an album");
        assert!(!r.live(1, "b3", t + 20, Some(""), Some(B)).await, "a text with an empty file id rode in on an album");
        assert!(!r.live(0, "a2", t + 30, Some("fa2"), Some(B)).await, "a file joined another member's album");
    }

    /// Files spaced just under the span never chain into one endless album, and an id
    /// used again once its album is over names a new post.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_album_ends_with_its_span() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(3_600);
        let t = now() - 3 * 3_600_000;
        assert!(r.part("first", t, A).await);
        assert!(r.part("edge", t + ALBUM_SPAN_MS, A).await, "a file at the end of the span");
        assert!(!r.part("past", t + ALBUM_SPAN_MS + 1, A).await, "a file past the span");
        assert!(!r.part("chained", t + 2 * ALBUM_SPAN_MS - 1, A).await, "a file chained to the last one");
        assert!(r.part("again", t + 3_600_000, A).await, "the id reused after the wait");
        assert!(!r.part("behind", t + 3_600_000 + ALBUM_SPAN_MS + 1, A).await, "the reused id skipped its own wait");

        let mut r = Room::new(5);
        assert!(r.part("s1", t, A).await);
        assert!(r.part("s2", t + ALBUM_SPAN_MS, A).await);
        assert!(r.text("s3", t + 2 * ALBUM_SPAN_MS - 1_000).await);
        assert!(!r.part("s4", t + 2 * ALBUM_SPAN_MS - 1, A).await, "a short wait hid the album's first file");
    }

    /// The wait runs from an album's first file, by stamps and by our clock alike.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn the_wait_runs_from_the_first_file() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(2);
        assert!(r.part("p1", now(), A).await);
        assert!(!r.text("soon", now()).await);
        tokio::time::sleep(Duration::from_millis(2_050)).await;
        assert!(r.part("p2", now(), A).await, "a file that took its time");
        let after = now();
        assert!(r.text("after", after).await, "a later file started the wait again");
        assert!(r.text("after", after).await, "a second copy of a post");
        assert!(r.part("p3", now(), A).await, "a file behind the next post");
        assert!(!r.text("next", now()).await, "the next post started no wait");
    }

    /// Stamps spaced over the window buy a new album nothing while our clock says wait.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_new_album_waits_by_our_clock() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(60);
        let t = now();
        assert!(r.part("p1", t, A).await);
        assert!(!r.part("spaced", t + 61_000, B).await, "a stamp in the future opened a second album");
        assert!(r.part("p2", t + 10, A).await);
        assert!(!r.part("spaced2", t + 62_000, B).await, "a file of the first album ended the wait");
        assert!(r.part("oldb", t - 61_000, B).await, "SETUP an old stamp alone opens an album");
        assert!(!r.part("newb", now(), B).await, "an album under way let in another one's file");
    }

    /// Our own next file always goes out: also while the first is still being converted
    /// (so not stored) and a post of ours from in between is, and past our stored rows'
    /// stamps running ahead of our clock.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_album_under_way_is_never_held_back() {
        let _g = crate::node::resolver::test_lock();
        let r = Room::new(60);
        let ann = r.ann.peer_id();
        let mut own = OwnAlbums::default();
        let store = MessageStore::open(&r.path, &r.pass).unwrap();
        let add = |mid: &str, ts: i64, file: Option<&str>, album: Option<&str>| {
            store.insert_channel_message(
                SID, "general", &ann, mid, true, ts, None, None, Some(mid), None, file, Some(ts * 1000), album,
                crate::storage::messages::RowV4::NONE,
            )
            .unwrap()
        };
        macro_rules! file {
            ($own:expr, $album:expr) => {
                file_send_refusal($own, &r.state, &ann, SID, "general", $album, &r.path, &r.pass).await
            };
        }
        assert_eq!(file!(&mut own, Some(A)), None);
        add("between", now(), None, None);
        assert_eq!(file!(&mut own, Some(A)), None, "a file of an album under way was held back");
        assert!(file!(&mut own, Some(B)).is_some_and(|e| e.starts_with("Slow mode is on. Wait ")), "a second album");
        assert!(file!(&mut own, Some(B)).is_some(), "asking twice let a second album through");
        assert!(file!(&mut own, None).is_some(), "a lone file");

        // A retry after a restart: only the store knows the album.
        add("p1", now() + 120_000, Some("f1"), Some(A));
        assert_eq!(file!(&mut OwnAlbums::default(), Some(A)), None, "a file of an album we hold was held back");
        let wait = send_refusal(&r.state, &ann, SID, "general", None, &r.path, &r.pass).await.expect("a post of ours dated ahead");
        assert!(wait.contains("Wait 180s") || wait.contains("Wait 179s"), "{wait}");

        // The span bounds what the sender remembers too.
        own.0.insert(B.into(), now() - ALBUM_SPAN_MS - 1);
        assert!(file!(&mut own, Some(B)).is_some(), "an album over long ago is still under way");
        assert!(!own.0.contains_key(B));
    }

    /// A stamp is the author's to pick: none may overflow the sums.
    #[test]
    fn extreme_stamps_are_judged() {
        let rows = [(i64::MIN, Some(A.to_string())), (i64::MAX, Some(A.to_string()))];
        for ts in [i64::MIN, 0, i64::MAX] {
            Posts::new(&rows).judge(&Post { mid: None, ts, album: Some(A) }, 1_000, i64::MAX);
        }
    }

    /// How many files dated NOW one member lands at once, each album begun by a file dated
    /// just past the window.
    async fn fresh_files_of_backdated_albums(seconds: u32) -> usize {
        let mut r = Room::new(seconds);
        let t = now();
        assert!(r.text("honest", t).await, "the member's one post of this window");
        let mut landed = 0;
        for k in 0..6i64 {
            let album = format!("33333333-3333-4333-8333-33333333333{k}");
            let old = t - i64::from(seconds) * 1000 - 1_000 - k;
            assert!(r.part(&format!("old{k}"), old, &album).await, "SETUP an old stamp alone opens an album, up in history");
            for i in 0..9 {
                landed += usize::from(r.part(&format!("new{k}x{i}"), now(), &album).await);
            }
        }
        landed
    }

    /// HOL-SEC-018 lets a backdated post in because it lands where it is dated; the files
    /// of an album it opens, dated now, would land at the bottom, so they wait like any post.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn review_backdated_opening_never_buys_fresh_files() {
        let _g = crate::node::resolver::test_lock();
        let landed = (fresh_files_of_backdated_albums(60).await, fresh_files_of_backdated_albums(300).await);
        assert_eq!(landed, (0, 0), "files dated now that landed inside the member's window (60 s, 300 s)");
    }

    /// The stamps of one album id can form several groups inside a long window; our clock
    /// let only one album begin, so ten files is all it gets.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn one_opening_by_our_clock_is_ten_files_whatever_their_stamps() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(3_600);
        let t = now();
        for i in 0..10 {
            assert!(r.part(&format!("p{i}"), t + i, A).await);
        }
        assert!(r.part("old", t - 3_660_000, A).await, "SETUP a second group begun by an old stamp");
        assert!(!r.part("extra", t - 3_540_000, A).await, "an eleventh file inside the window");
    }

    /// Our own restart forgets the clock: the rest of an honest album still lands.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_album_survives_our_restart() {
        let _g = crate::node::resolver::test_lock();
        let mut r = Room::new(60);
        let t = now() - 100;
        assert!(r.part("p1", t, A).await);
        r.clock = SlowModeClock::default();
        for i in 2..6 {
            assert!(r.part(&format!("p{i}"), t + i, A).await, "file {i} after a restart");
        }
        assert!(!r.text("t", t + 50).await, "the restart ended the wait");
    }

    /// An album is forgotten with its span, whoever posts next, and one begun again under
    /// the same id counts anew.
    #[test]
    fn the_clock_forgets_an_album_after_its_span() {
        let mut clock = SlowModeClock::default();
        let start = Instant::now();
        let seat = |who: &str| ("s".to_string(), "c".to_string(), who.to_string());
        let file = |mid: &'static str| Post { mid: Some(mid), ts: 0, album: Some(A) };
        let span = Duration::from_millis(ALBUM_SPAN_MS.unsigned_abs());
        clock.begin(seat("ann"), &file("p1"), start);
        assert!(clock.takes_in(&seat("ann"), &file("p2"), start + span));
        assert!(!clock.takes_in(&seat("ann"), &file("p3"), start + span + Duration::from_millis(1)), "a file past the span");
        assert!(!clock.takes_in(&seat("bob"), &file("p4"), start), "another member's file");
        clock.begin(seat("ann"), &file("q1"), start + span);
        assert_eq!(clock.albums[&seat("ann")].len(), 1, "one id is held twice");
        assert!(clock.takes_in(&seat("ann"), &file("p3"), start + span * 2));
        clock.begin(seat("bob"), &Post { mid: Some("t"), ts: 0, album: None }, start + span * 3);
        assert!(clock.albums.is_empty(), "albums over long ago are kept");
    }
}
