use super::*;
use crate::crdt::server_state::MemberInfo;
use crate::node::types::{HavenMessage, MessageEnvelope};
use crate::node::ws_client::WsCommand;

/// One node ("me", running on "my-pc") with a store, servers and rooms of its own. Every
/// other identity is a device named like its master unless a test links one.
struct Node {
    _tmp: crate::test_tmp::TestDir,
    db: String,
    pass: String,
    servers: HashMap<String, ServerState>,
    rooms: HashMap<String, HashSet<String>>,
    tx: tokio::sync::mpsc::UnboundedSender<WsCommand>,
    rx: tokio::sync::mpsc::UnboundedReceiver<WsCommand>,
    asks: BackgroundAsks,
    /// Devices we hold no Olm session with.
    keyless: HashSet<String>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Node {
    fn drop(&mut self) {
        crate::node::blocklist::clear_for_test();
        crate::node::resolver::clear_all();
    }
}

const ME: &str = "me";
const OWNER: &str = "owner";

fn hash(n: u8) -> String {
    hex::encode([n; 32])
}

fn still(n: u8) -> String {
    format!("1:{}", hash(n))
}

impl Node {
    fn new() -> Self {
        let lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        crate::node::resolver::update("my-pc", ME);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (db, pass) = (tmp.path().join("b.db").to_str().unwrap().to_string(), "ef".repeat(32));
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        drop(crate::storage::MessageStore::open(&db, &pass).unwrap());
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            _tmp: tmp, db, pass, servers: HashMap::new(), rooms: HashMap::new(), tx, rx,
            asks: BackgroundAsks { gap_first: Duration::from_secs(60), ..Default::default() },
            keyless: HashSet::new(), _lock: lock,
        }
    }

    fn store(&self) -> crate::storage::MessageStore {
        crate::storage::MessageStore::open(&self.db, &self.pass).unwrap()
    }

    /// `who`'s stored profile names `value`.
    fn wears(&self, who: &str, value: &str) {
        let store = self.store();
        let at = store.load_profile_light(who).unwrap().map_or(1, |p| p.updated_at + 1);
        store.save_profile(who, who, "", "", at, None, None, "", None, None, None, None, None, None, None).unwrap();
        assert!(store.set_background(who, value, None, at).unwrap());
    }

    fn server(&mut self, id: &str, members: &[&str]) {
        let mut state = ServerState::new(id.into(), "S".into(), members[0].into());
        for m in members {
            state.members.insert(m.to_string(), MemberInfo { peer_id: m.to_string(), display_name: String::new() });
        }
        self.servers.insert(id.into(), state);
    }

    fn room(&mut self, room: &str, devices: &[&str]) {
        self.rooms.insert(room.into(), devices.iter().map(|d| d.to_string()).collect());
    }

    fn step<T>(&mut self, f: impl FnOnce(&mut BackgroundAsks, Ctx<'_>) -> T) -> T {
        let keyless = &self.keyless;
        let ctx = Ctx {
            ws_cmd_tx: &self.tx, ws_room_peers: &self.rooms, server_states: &self.servers,
            local_master: ME, local_device: "my-pc", db_path: &self.db, db_passphrase: &self.pass,
            has_session: &|d: &str| !keyless.contains(d),
        };
        f(&mut self.asks, ctx)
    }

    fn open_card(&mut self, owner: &str, servers: &[&str]) {
        let servers = servers.iter().map(|s| s.to_string()).collect();
        self.step(|a, ctx| a.request(ctx, owner, servers));
    }

    fn says_missing(&mut self, device: &str, hashes: &[String]) {
        self.step(|a, ctx| {
            a.on_missing(device, hashes);
            a.pump(ctx, Instant::now());
        });
    }

    /// The holder of `owner`'s turn has been silent for as long as it may.
    fn falls_silent(&mut self, owner: &str) {
        self.asks.asks.get_mut(owner).unwrap().turn.as_mut().expect("a holder is being waited for").until = Instant::now();
        self.step(|a, ctx| a.on_tick(ctx));
    }

    /// Requests sent since the last call: (device, room, hash).
    fn sent(&mut self) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            let WsCommand::Carry { device, room, json, .. } = cmd else { continue };
            let Ok(MessageEnvelope::Carried { msg, .. }) = serde_json::from_str::<MessageEnvelope>(&json) else { continue };
            if let HavenMessage::EmoteRequest { hashes } = *msg {
                out.extend(hashes.into_iter().map(|h| (device.clone(), room.clone().unwrap_or_default(), h)));
            }
        }
        out
    }

    fn asked(&mut self) -> Vec<String> {
        self.sent().into_iter().map(|(device, ..)| device).collect()
    }
}

#[test]
fn background_asks_go_to_our_devices_the_owner_friends_then_members_one_at_a_time() {
    let mut n = Node::new();
    crate::node::resolver::update("my-tablet", ME);
    crate::node::resolver::update("owner-phone", OWNER);
    // A link that outlived the removal of its device.
    crate::node::resolver::mark_revoked(&["gone-phone".to_string()]);
    crate::node::resolver::update("gone-phone", OWNER);
    crate::node::blocklist::block("enemy");
    let both = format!("1:{}:{}", hash(1), hash(2));
    n.wears(OWNER, &both);
    n.store().save_friend("pal", "accepted", "outgoing", 1).unwrap();
    n.server("s1", &[OWNER, ME, "pal", "m1", "m2", "enemy"]);
    n.room("own", &["my-pc", "my-tablet"]);
    n.room("dm", &["my-pc", "owner-phone", "gone-phone"]);
    n.room("s1", &["my-pc", "pal", "m1", "m2", "enemy", "outsider"]);
    n.open_card(OWNER, &["s1"]);

    let mut order = Vec::new();
    for _ in 0..5 {
        let sent = n.sent();
        assert_eq!(sent.len(), 2, "one holder, asked for both pictures: {sent:?}");
        assert_eq!(sent[0].0, sent[1].0, "the same one, so one person learns");
        assert_eq!([&sent[0].2, &sent[1].2], [&hash(1), &hash(2)], "the still first");
        order.push(sent[0].0.clone());
        n.says_missing(&sent[0].0, &[hash(1), hash(2)]);
    }
    assert_eq!(order[..3], ["my-tablet", "owner-phone", "pal"]);
    order[3..].sort();
    assert_eq!(order[3..], ["m1", "m2"], "never this device, a removed one, a blocked person or a non-member");
    assert!(n.sent().is_empty(), "nobody is left");
}

#[test]
fn background_helpers_are_picked_at_random() {
    let mut firsts = HashSet::new();
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.server("s1", &[OWNER, ME, "m1", "m2", "m3"]);
    n.room("s1", &["my-pc", "m1", "m2", "m3"]);
    for _ in 0..60 {
        n.asks = BackgroundAsks::default();
        n.open_card(OWNER, &["s1"]);
        firsts.extend(n.asked());
    }
    assert_eq!(firsts.len(), 3, "one in 10^10 runs misses somebody: {firsts:?}");
}

/// Rule 1: only a real server that seats the owner and us shows its members the hash.
#[test]
fn background_helpers_come_only_from_a_server_that_seats_the_owner_and_us() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    let meeting = format!("{}x", crate::node::conference::CONF_SID_PREFIX);
    n.server("no-owner", &[ME, "m1"]);
    n.server("not-ours", &[OWNER, "m2"]);
    n.server(&meeting, &[OWNER, ME, "m3"]);
    for (room, who) in [("no-owner", "m1"), ("not-ours", "m2"), (meeting.as_str(), "m3"), ("unknown", "m4")] {
        n.room(room, &["my-pc", who]);
    }
    n.open_card(OWNER, &["no-owner", "not-ours", &meeting, "unknown"]);
    assert!(n.sent().is_empty());
    n.server("shared", &[OWNER, ME, "m5"]);
    n.room("shared", &["my-pc", "m5"]);
    n.open_card(OWNER, &["shared"]);
    assert_eq!(n.sent(), [("m5".to_string(), "shared".to_string(), hash(1))], "CONTROL");
    // The owner leaves: the ask still waits, and nobody in there is asked any more.
    n.room("shared", &["my-pc", "m6"]);
    n.server("shared", &[ME, "m5", "m6"]);
    n.falls_silent(OWNER);
    assert!(n.sent().is_empty(), "judged when asking, not when the card opened");
}

/// Rule 2: a blocked person is neither the owner nor the helper of an ask, and one
/// blocked while we wait for them is dropped.
#[test]
fn background_a_blocked_person_is_never_asked() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.server("s1", &[OWNER, ME, "m1"]);
    n.open_card(OWNER, &["s1"]);
    assert_eq!(n.asks.asks.len(), 1, "it waits for somebody to arrive");
    crate::node::blocklist::block(OWNER);
    n.room("s1", &["my-pc", OWNER, "m1"]);
    n.step(|a, ctx| a.on_arrival(ctx, "s1", OWNER));
    assert!(n.sent().is_empty());
    assert!(n.asks.asks.is_empty(), "the ask is dropped");
    n.open_card(OWNER, &["s1"]);
    assert!(n.sent().is_empty() && n.asks.asks.is_empty(), "nor is a new one taken");

    crate::node::blocklist::unblock(OWNER);
    crate::node::blocklist::block("m1");
    n.room("s1", &["my-pc", "m1"]);
    n.open_card(OWNER, &["s1"]);
    n.step(|a, ctx| a.on_arrival(ctx, "s1", "m1"));
    assert!(n.sent().is_empty(), "a blocked helper");
    crate::node::blocklist::unblock("m1");
    n.step(|a, ctx| a.on_arrival(ctx, "s1", "m1"));
    assert_eq!(n.asked(), ["m1"], "CONTROL");
    // Blocked with the ask idle: the slow tick drops it without anybody arriving.
    crate::node::blocklist::block(OWNER);
    n.step(|a, ctx| a.on_tick(ctx));
    assert!(n.asks.asks.is_empty());
}

/// Rule 3: twelve helpers at most, and the owner outside that count, asked again each
/// time they come back.
#[test]
fn background_the_owner_is_asked_after_a_full_round_and_again_on_return() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    let members: Vec<String> = (0..20).map(|i| format!("m{i:02}")).collect();
    let mut seated = vec![OWNER, ME];
    seated.extend(members.iter().map(String::as_str));
    n.server("s1", &seated);
    let mut here = vec!["my-pc"];
    here.extend(members.iter().map(String::as_str));
    n.room("s1", &here);
    n.open_card(OWNER, &["s1"]);
    let mut helpers = Vec::new();
    while let [helper] = &n.asked()[..] {
        helpers.push(helper.clone());
        n.says_missing(helper, &[hash(1)]);
    }
    assert_eq!(helpers.len(), MAX_HELPERS);
    n.step(|a, ctx| a.on_arrival(ctx, "s1", "m19"));
    assert!(n.sent().is_empty(), "no thirteenth helper");

    n.room("dm", &["my-pc", OWNER]);
    n.step(|a, ctx| a.on_arrival(ctx, "dm", OWNER));
    assert_eq!(n.asked(), [OWNER]);
    n.says_missing(OWNER, &[hash(1)]);
    // The same return seen in another room is not another ask; a later return is.
    n.asks.asks.get_mut(OWNER).unwrap().asked.insert(OWNER.into(), Instant::now());
    n.step(|a, ctx| a.on_arrival(ctx, "s1", OWNER));
    assert!(n.sent().is_empty());
    let long_ago = Instant::now().checked_sub(AGAIN).unwrap();
    n.asks.asks.get_mut(OWNER).unwrap().asked.insert(OWNER.into(), long_ago);
    n.step(|a, ctx| a.on_arrival(ctx, "dm", OWNER));
    assert_eq!(n.asked(), [OWNER], "back online, asked again");
}

/// An owner who is here but lacks the picture leaves all twelve places to the helpers.
#[test]
fn background_the_owner_takes_no_helpers_place() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    let members: Vec<String> = (0..20).map(|i| format!("m{i:02}")).collect();
    let mut seated = vec![OWNER, ME];
    seated.extend(members.iter().map(String::as_str));
    n.server("s1", &seated);
    let mut here = vec!["my-pc"];
    here.extend(members.iter().map(String::as_str));
    n.room("s1", &here);
    n.room("dm", &["my-pc", OWNER]);
    n.open_card(OWNER, &["s1"]);
    assert_eq!(n.asked(), [OWNER], "precondition: the owner is asked first");
    n.says_missing(OWNER, &[hash(1)]);
    let mut helpers = 0;
    while let [helper] = &n.asked()[..] {
        helpers += 1;
        n.says_missing(helper, &[hash(1)]);
    }
    assert_eq!(helpers, MAX_HELPERS);
}

/// Rule 4: "missing" counts from the holder being waited for, once for each picture.
#[test]
fn background_missing_counts_only_from_the_holder_asked_last() {
    let mut n = Node::new();
    n.wears(OWNER, &format!("1:{}:{}", hash(1), hash(2)));
    n.server("s1", &[OWNER, ME, "m1", "m2", "m3", "m4"]);
    n.room("s1", &["my-pc", "m1", "m2", "m3", "m4"]);
    n.open_card(OWNER, &["s1"]);
    let first = n.asked()[0].clone();
    n.says_missing(&first, &[hash(1)]);
    assert!(n.sent().is_empty(), "it has said nothing of the animation yet");
    n.says_missing(&first, &[hash(2)]);
    let second = n.asked()[0].clone();
    assert_ne!(first, second);
    for _ in 0..5 {
        n.says_missing(&first, &[hash(1), hash(2)]);
        n.says_missing("m9", &[hash(1), hash(2)]);
    }
    assert!(n.sent().is_empty(), "one device walked us through the others");
    n.says_missing(&second, &[hash(1), hash(2)]);
    assert_eq!(n.asked().len(), 2, "CONTROL: the one being waited for moves us on");
}

/// Rule 5: a kind of its own, capped for each part, reachable only by person.
#[test]
fn background_has_its_own_kind_and_caps() {
    let mut n = Node::new();
    n.wears(OWNER, &format!("1:{}:{}", hash(1), hash(2)));
    n.open_card(OWNER, &[]);
    assert_eq!(n.asks.recv_cap(&hash(1)), Some(500_000), "a still");
    assert_eq!(n.asks.recv_cap(&hash(2)), Some(2 * 1024 * 1024), "an animation");
    assert_eq!(n.asks.recv_cap(&hash(3)), None, "never asked for");
    assert_eq!(AssetKind::from_db_kind(AssetKind::BackgroundStill.db_kind()), None);
    assert_eq!(AssetKind::BackgroundAnimation.db_kind(), AssetKind::BackgroundStill.db_kind());
    assert_ne!(AssetKind::BackgroundStill.db_kind(), AssetKind::Profile.db_kind());
    // One hash, a still for one person and an animation for another: the wider cap.
    n.wears("other", &format!("1:{}:{}", hash(4), hash(1)));
    n.open_card("other", &[]);
    assert_eq!(n.asks.recv_cap(&hash(1)), Some(2 * 1024 * 1024));
}

#[test]
fn background_a_silent_holder_is_passed_over_and_a_sending_one_is_given_time() {
    let mut n = Node::new();
    n.wears(OWNER, &format!("1:{}:{}", hash(1), hash(2)));
    n.server("s1", &[OWNER, ME, "m1", "m2"]);
    n.room("s1", &["my-pc", "m1", "m2"]);
    n.open_card(OWNER, &["s1"]);
    assert!(n.asks.waits_on_a_holder());
    let first = n.asked()[0].clone();
    n.step(|a, ctx| a.on_tick(ctx));
    assert!(n.sent().is_empty(), "its time is not up");
    n.falls_silent(OWNER);
    let second = n.asked()[0].clone();
    assert_ne!(first, second);
    let until = |n: &Node| n.asks.asks[OWNER].turn.as_ref().unwrap().until;
    let before = until(&n);
    // The one passed over answers late: taken, and the second is still waited for.
    n.asks.on_bytes(&first, &hash(1));
    assert_eq!(until(&n), before);
    assert_eq!(n.asks.recv_cap(&hash(1)), None, "the still is answered");
    n.asks.on_bytes(&second, &hash(2));
    assert!(n.asks.asks.is_empty() && !n.asks.waits_on_a_holder(), "both are here");

    n.open_card(OWNER, &["s1"]);
    let holder = n.asked()[0].clone();
    n.asks.on_bytes(&holder, &hash(1));
    let left = until(&n).duration_since(Instant::now());
    assert!(left > SILENT, "with one picture sent, the other has {left:?} to cross");
    n.falls_silent(OWNER);
    assert_eq!(n.sent().iter().map(|s| &s.2).collect::<Vec<_>>(), [&hash(2)], "only what is still missing");
}

/// P2-1: one waiting picture for a person, the newest, and changes are spaced out.
#[test]
fn background_a_changing_picture_keeps_one_ask_and_is_paced() {
    let mut n = Node::new();
    n.room("dm", &["my-pc", OWNER]);
    let hashes = |n: &mut Node| n.sent().into_iter().map(|s| s.2).collect::<Vec<_>>();
    n.wears(OWNER, &still(1));
    n.open_card(OWNER, &[]);
    assert_eq!(hashes(&mut n), [hash(1)]);
    n.open_card(OWNER, &[]);
    assert!(n.sent().is_empty(), "opening the card again asks nobody again");
    n.wears(OWNER, &still(2));
    n.open_card(OWNER, &[]);
    assert_eq!(hashes(&mut n), [hash(2)], "an ordinary second pick at once");
    assert_eq!(n.asks.recv_cap(&hash(1)), None, "the older ask is gone");
    for i in 3..9 {
        n.wears(OWNER, &still(i));
        n.open_card(OWNER, &[]);
        n.step(|a, ctx| a.on_tick(ctx));
    }
    assert!(n.sent().is_empty(), "the next ones wait");
    assert_eq!(n.asks.asks.len(), 1);
    let past = n.asks.gap_first;
    n.asks.pace.get_mut(OWNER).unwrap().last -= past;
    n.step(|a, ctx| a.on_tick(ctx));
    assert_eq!(hashes(&mut n), [hash(8)], "then the newest, never one in between");

    // A new picture every ten seconds for a day.
    let (mut asks, start) = (BackgroundAsks { gap_first: Duration::from_secs(60), ..Default::default() }, Instant::now());
    let mut pulls = 0;
    for i in 0..8_640u64 {
        let now = start + Duration::from_secs(i * 10);
        if asks.may_pull(OWNER, now) {
            asks.note_pull(OWNER, now);
            pulls += 1;
        }
    }
    assert!((9..=14).contains(&pulls), "a day of changes cost {pulls} pulls");
}

/// P2-2: somebody who names another person's picture as their own, and never answers for
/// it, must not keep us from asking the person it belongs to.
#[test]
fn rev187_a_second_owner_of_a_waiting_picture_is_asked_too() {
    let mut n = Node::new();
    n.room("dm1", &["my-pc", "copycat"]);
    n.room("dm2", &["my-pc", OWNER]);
    n.wears("copycat", &still(1));
    n.wears(OWNER, &still(1));
    n.open_card("copycat", &[]);
    assert_eq!(n.asked(), ["copycat"]);
    n.open_card(OWNER, &[]);
    assert_eq!(n.asked(), [OWNER], "the picture's real owner is never asked");
    n.asks.on_bytes(OWNER, &hash(1));
    assert!(n.asks.asks.is_empty(), "one copy answers both");
}

#[test]
fn background_an_ask_outlives_the_connection_and_goes_on_when_somebody_arrives() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.server("s1", &[OWNER, ME, "m1", "m2"]);
    n.open_card(OWNER, &["s1"]);
    assert!(n.sent().is_empty() && !n.asks.waits_on_a_holder(), "nobody is here");
    n.room("elsewhere", &["my-pc", "m1"]);
    n.step(|a, ctx| a.on_arrival(ctx, "elsewhere", "m1"));
    assert!(n.sent().is_empty(), "a room the card has nothing to do with");
    n.room("s1", &["my-pc", "m1"]);
    n.step(|a, ctx| a.on_room_listed(ctx, "s1"));
    assert_eq!(n.asked(), ["m1"]);
    n.asks.on_disconnect();
    n.rooms.clear();
    n.room("s1", &["my-pc", "m1"]);
    n.step(|a, ctx| a.on_room_listed(ctx, "s1"));
    assert!(n.sent().is_empty(), "m1 was told once");
    n.room("dm", &["my-pc", OWNER]);
    n.step(|a, ctx| a.on_arrival(ctx, "dm", OWNER));
    assert_eq!(n.asked(), [OWNER]);
    n.asks.on_disconnect();
    n.step(|a, ctx| a.on_room_listed(ctx, "dm"));
    assert_eq!(n.asked(), [OWNER], "a new socket asks the owner again");
    // The bytes landed another way: nobody else is asked.
    n.store().save_asset_blob(&hash(1), b"held", false, "profile").unwrap();
    n.room("s1", &["my-pc", "m1", "m2"]);
    n.falls_silent(OWNER);
    assert!(n.sent().is_empty() && n.asks.asks.is_empty());
}

#[test]
fn background_asks_are_bounded_in_number_and_at_once() {
    let mut n = Node::new();
    let people: Vec<String> = (0..MAX_PEOPLE + 6).map(|i| format!("p{i:03}")).collect();
    for (i, who) in people.iter().enumerate() {
        n.wears(who, &still(i as u8));
        n.open_card(who, &[]);
    }
    assert_eq!(n.asks.asks.len(), MAX_PEOPLE);
    assert!(!n.asks.asks.contains_key(&people[0]) && n.asks.asks.contains_key(people.last().unwrap()));
    // Everybody appears at once: a few at a time, the card opened last first.
    let here: Vec<&str> = people.iter().map(String::as_str).chain(["my-pc"]).collect();
    n.room("big", &here);
    n.step(|a, ctx| a.on_room_listed(ctx, "big"));
    let asked = n.asked();
    assert_eq!(asked.len(), MAX_OPEN);
    assert_eq!(&asked[0], people.last().unwrap());
    let answered = n.asks.asks[&asked[0]].missing[0].0.clone();
    n.step(|a, ctx| {
        a.on_bytes(&asked[0], &answered);
        a.pump(ctx, Instant::now());
    });
    assert_eq!(n.asked().len(), 1, "one answered lets one more go");
}

/// P2-4: bytes past a still's own cap are not kept, and since every holder would send the
/// same ones, nobody else is asked for them.
#[test]
fn background_a_still_past_its_cap_is_dropped_and_not_fetched_again() {
    use sha2::Digest;
    let mut n = Node::new();
    let mut bytes = b"RIFF____WEBPVP8 ".to_vec();
    bytes.resize(AssetKind::BackgroundStill.recv_cap() + 1, 7);
    let name = hex::encode(sha2::Sha256::digest(&bytes));
    n.wears(OWNER, &format!("1:{name}"));
    n.server("s1", &[OWNER, ME, "m1", "m2"]);
    n.room("s1", &["my-pc", "m1", "m2"]);
    n.open_card(OWNER, &["s1"]);
    let holder = n.asked()[0].clone();
    let bundle = String::from_utf8(crate::api::showcase::encode_asset_bundle(&[(name.clone(), bytes)])).unwrap();
    let (events, _rx) = tokio::sync::mpsc::channel(4);
    let mut all = crate::node::emotes::AssetAsks { backgrounds: std::mem::take(&mut n.asks), ..Default::default() };
    let ctx = Ctx {
        ws_cmd_tx: &n.tx, ws_room_peers: &n.rooms, server_states: &n.servers,
        local_master: ME, local_device: "my-pc", db_path: &n.db, db_passphrase: &n.pass, has_session: &|_: &str| true,
    };
    crate::node::emotes::handle_emote_assets(ctx, &events, &mut all, &holder, bundle, Vec::new());
    n.asks = all.backgrounds;
    assert!(n.sent().is_empty(), "the next holder would send the same bytes");
    assert!(n.asks.asks.is_empty());
    assert!(!n.store().has_emote_blob(&name).unwrap());
}

/// A person who keeps asking for backgrounds is told "missing" once past the budget;
/// our own devices and every other kind of asset are served as before.
#[test]
fn background_serving_is_limited_for_each_asker() {
    let mut n = Node::new();
    crate::node::resolver::update("my-tablet", ME);
    crate::node::resolver::update("asker-pc", "asker");
    crate::node::resolver::update("asker-phone", "asker");
    let store = n.store();
    store.save_asset_blob(&hash(1), b"background", false, AssetKind::BackgroundStill.db_kind()).unwrap();
    store.save_asset_blob(&hash(2), b"sticker", false, "sticker").unwrap();
    let serves = |n: &mut Node, asker: &str| -> Vec<bool> {
        crate::node::emotes::handle_emote_request(
            &n.tx, &mut n.asks, asker, vec![hash(1), hash(2)], ME, &n.db, &n.pass,
        );
        let Ok(WsCommand::Carry { json, .. }) = n.rx.try_recv() else { panic!("no answer") };
        let Ok(MessageEnvelope::Carried { msg, .. }) = serde_json::from_str::<MessageEnvelope>(&json) else { panic!() };
        let HavenMessage::EmoteAssets { missing, .. } = *msg else { panic!() };
        [hash(1), hash(2)].iter().map(|h| !missing.contains(h)).collect()
    };
    assert_eq!(serves(&mut n, "asker-pc"), [true, true]);
    n.asks.note_served("asker-pc", SERVE_BYTES, Instant::now());
    assert_eq!(serves(&mut n, "asker-phone"), [false, true], "whichever device asks");
    assert_eq!(serves(&mut n, "somebody"), [true, true]);
    n.asks.note_served("my-tablet", SERVE_BYTES, Instant::now());
    assert_eq!(serves(&mut n, "my-tablet"), [true, true], "our own devices");
    let later = Instant::now() + SERVE_WINDOW;
    assert!(n.asks.may_serve("asker-pc", ME, later), "the window passes");
}

/// The app names every server a person is in, the shared ones anywhere among them.
#[test]
fn background_servers_we_do_not_share_take_no_place_from_one_we_do() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.server("shared", &[OWNER, ME, "m1"]);
    n.room("shared", &["my-pc", "m1"]);
    let mut named: Vec<String> = (0..MAX_SERVERS).map(|i| format!("elsewhere{i}")).collect();
    named.push("shared".into());
    n.open_card(OWNER, &named.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(n.asked(), ["m1"]);
}

/// A card opened again from a server, after nobody could be asked, goes on past the first
/// helper it finds there.
#[test]
fn background_an_ask_that_found_nobody_goes_on_once_a_server_is_named() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.server("s1", &[OWNER, ME, "m1", "m2"]);
    n.room("s1", &["my-pc", "m1", "m2"]);
    n.open_card(OWNER, &[]);
    assert!(n.sent().is_empty(), "nobody may be asked without a server");
    n.open_card(OWNER, &["s1"]);
    let first = n.asked()[0].clone();
    n.falls_silent(OWNER);
    let second = n.asked();
    assert!(second.len() == 1 && second[0] != first, "{first} fell silent, then {second:?}");
}

/// One card opened once, its owner away and nobody holding the picture: how many people
/// hear of it while the app only loses and finds its connection.
#[test]
fn last187_one_opened_card_is_told_to_twelve_people_not_to_the_whole_server() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    let members: Vec<String> = (0..40).map(|i| format!("m{i:02}")).collect();
    let mut seated = vec![OWNER, ME];
    seated.extend(members.iter().map(String::as_str));
    n.server("s1", &seated);
    let mut here = vec!["my-pc"];
    here.extend(members.iter().map(String::as_str));
    n.room("s1", &here);
    n.open_card(OWNER, &["s1"]);
    let mut told = HashSet::new();
    for _ in 0..8 {
        while let [helper] = &n.asked()[..] {
            told.insert(helper.clone());
            n.says_missing(helper, &[hash(1)]);
        }
        // The card is long closed; only the connection comes and goes.
        n.asks.on_disconnect();
        n.step(|a, ctx| a.on_room_listed(ctx, "s1"));
    }
    assert!(told.len() <= MAX_HELPERS, "one opened card was told to {} people", told.len());
}

/// The connection drops while a helper is still being waited for: it is not asked twice,
/// and it keeps its place among the twelve.
#[test]
fn last187_a_session_lost_in_the_middle_of_a_turn_asks_nobody_twice() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    let members: Vec<String> = (0..40).map(|i| format!("m{i:02}")).collect();
    let mut seated = vec![OWNER, ME];
    seated.extend(members.iter().map(String::as_str));
    n.server("s1", &seated);
    let mut here = vec!["my-pc"];
    here.extend(members.iter().map(String::as_str));
    n.room("s1", &here);
    n.open_card(OWNER, &["s1"]);
    let mut told = Vec::new();
    for _ in 0..30 {
        told.extend(n.asked());
        n.asks.on_disconnect();
        n.step(|a, ctx| a.on_room_listed(ctx, "s1"));
    }
    let people: HashSet<&String> = told.iter().collect();
    assert_eq!((told.len(), people.len()), (MAX_HELPERS, MAX_HELPERS), "{told:?}");
}

/// Opening the card again is a new wish: everybody may be asked afresh, the owner first.
#[test]
fn last187_a_card_opened_again_asks_afresh() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.server("s1", &[OWNER, ME, "m1", "m2"]);
    n.room("s1", &["my-pc", OWNER, "m1", "m2"]);
    for opening in 0..3 {
        n.open_card(OWNER, &["s1"]);
        let mut told = Vec::new();
        while let [holder] = &n.asked()[..] {
            told.push(holder.clone());
            n.says_missing(holder, &[hash(1)]);
        }
        assert_eq!(told.first().map(String::as_str), Some(OWNER), "opening {opening}");
        told.sort();
        assert_eq!(told, ["m1", "m2", OWNER], "opening {opening}");
    }
}

/// The app reads again when one of two pictures arrives and asks for the other: the same
/// opening, so whoever was told stays told. A later request is a new one.
#[test]
fn last187_asking_for_the_second_picture_is_not_another_opening() {
    let mut n = Node::new();
    n.wears(OWNER, &format!("1:{}:{}", hash(1), hash(2)));
    n.server("s1", &[OWNER, ME, "m1"]);
    n.room("s1", &["my-pc", "m1"]);
    n.open_card(OWNER, &["s1"]);
    assert_eq!(n.asked().len(), 2);
    n.step(|a, ctx| {
        a.on_bytes("m1", &hash(1));
        a.on_missing("m1", &[hash(2)]);
        a.pump(ctx, Instant::now());
    });
    n.open_card(OWNER, &["s1"]);
    assert!(n.sent().is_empty(), "m1 has said it lacks the animation");
    n.asks.asks.get_mut(OWNER).unwrap().half_at = Instant::now().checked_sub(REREAD);
    n.open_card(OWNER, &["s1"]);
    assert_eq!(n.sent(), [("m1".to_string(), "s1".to_string(), hash(2))]);
}

/// Two surfaces show the card, or it is closed and opened while somebody is being waited
/// for: the twelve are for all of it.
#[test]
fn last187_a_card_opened_again_in_the_middle_of_a_turn_goes_on_as_it_was() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    let members: Vec<String> = (0..40).map(|i| format!("m{i:02}")).collect();
    let mut seated = vec![OWNER, ME];
    seated.extend(members.iter().map(String::as_str));
    n.server("s1", &seated);
    let mut here = vec!["my-pc"];
    here.extend(members.iter().map(String::as_str));
    n.room("s1", &here);
    n.open_card(OWNER, &["s1"]);
    let mut told = Vec::new();
    for _ in 0..30 {
        let [helper] = &n.asked()[..] else { break };
        told.push(helper.clone());
        n.open_card(OWNER, &["s1"]);
        assert!(n.sent().is_empty(), "the one being waited for is enough");
        n.says_missing(helper, &[hash(1)]);
    }
    assert_eq!(told.len(), MAX_HELPERS);
}

/// A picture the owner changed while the ask waits, and our own profile coming in from
/// another device of ours, open no card: no helper is told beyond the twelve.
#[test]
fn last187_a_changed_picture_and_our_own_profile_tell_nobody_new() {
    let mut n = Node::new();
    let members: Vec<String> = (0..40).map(|i| format!("m{i:02}")).collect();
    let mut here = vec!["my-pc"];
    here.extend(members.iter().map(String::as_str));
    n.room("s1", &here);
    for owner in [OWNER, ME] {
        let mut seated = vec![OWNER, ME];
        seated.extend(members.iter().map(String::as_str));
        n.server("s1", &seated);
        n.wears(owner, &still(1));
        n.open_card(owner, &["s1"]);
        let mut told = HashSet::new();
        for round in 2..6 {
            while let [helper] = &n.asked()[..] {
                told.insert(helper.clone());
                let all: Vec<String> = (1..6).map(hash).collect();
                n.says_missing(helper, &all);
            }
            if owner == ME {
                n.step(|a, ctx| a.fetch_own(ctx));
            } else {
                n.wears(owner, &still(round));
                n.asks.pace.clear();
                n.step(|a, ctx| a.on_arrival(ctx, "s1", "m39"));
                n.asks.asks.get_mut(owner).unwrap().stuck = false;
                n.step(|a, ctx| a.pump(ctx, Instant::now()));
            }
        }
        assert_eq!(told.len(), MAX_HELPERS, "{owner}");
    }
}

/// A helper without an Olm session is told nothing, now or later, while another can be
/// asked; it is asked once the session is there. The owner's request may wait for one.
#[test]
fn last187_a_helper_without_a_session_waits_for_one() {
    let mut n = Node::new();
    n.wears(OWNER, &still(1));
    n.keyless = ["m1", "m2", OWNER].map(str::to_string).into();
    n.server("s1", &[OWNER, ME, "m1", "m2", "m3"]);
    n.room("s1", &["my-pc", OWNER, "m1", "m2", "m3"]);
    n.open_card(OWNER, &["s1"]);
    let next = |n: &mut Node| match n.rx.try_recv() {
        Ok(WsCommand::Carry { device, no_session, .. }) => Some((device, no_session)),
        _ => None,
    };
    use crate::node::olm_lane::NoSession;
    assert_eq!(next(&mut n), Some((OWNER.to_string(), NoSession::Queue)));
    n.falls_silent(OWNER);
    assert_eq!(next(&mut n), Some(("m3".to_string(), NoSession::Drop)), "nothing of it is ever parked");
    n.falls_silent(OWNER);
    assert_eq!(next(&mut n), None, "m1 and m2 hear nothing");
    n.keyless.remove("m2");
    n.step(|a, ctx| a.on_tick(ctx));
    assert_eq!(next(&mut n), None, "not looked at every second");
    n.asks.asks.get_mut(OWNER).unwrap().look_again = Some(Instant::now());
    n.step(|a, ctx| a.on_tick(ctx));
    assert_eq!(next(&mut n).map(|(d, _)| d).as_deref(), Some("m2"));
}
