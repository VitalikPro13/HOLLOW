use super::*;
use crate::crdt::admin_lww::AdminLwwReg;
use crate::crdt::hlc::HlcTimestamp;
use crate::crdt::operations::MemberRole;
use crate::crdt::server_state::{ChannelType, ChannelVisibility, MemberInfo};
use crate::node::resolver;

const SID: &str = "srv";
const BEGAN: i64 = 1_000_000;

/// "me" (device "my-dev") sits in `v1` of a server owned by "own"; "mod" (device "mod-dev")
/// and "mod2" are moderators, "adm" an admin, "mem" a member.
struct World {
    book: MoveBook,
    states: HashMap<String, ServerState>,
    participants: Participants,
    call_book: CallBook,
    _g: std::sync::MutexGuard<'static, ()>,
}

impl World {
    fn new() -> Self {
        let _g = resolver::test_lock();
        resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut state = ServerState::new(SID.into(), "s".into(), "own".into());
        let first = state.channels.values().next().unwrap().clone();
        for cid in ["v1", "v2", "staff", "text"] {
            let mut ch = first.clone();
            ch.channel_id = cid.into();
            ch.channel_type = if cid == "text" { ChannelType::Text } else { ChannelType::Voice };
            state.channels.insert(cid.into(), ch);
        }
        state.channels.get_mut("staff").unwrap().visibility = ChannelVisibility::ModeratorPlus;
        let mut w = Self {
            book: MoveBook::default(),
            states: HashMap::from([(SID.to_string(), state)]),
            participants: HashMap::from([(format!("{SID}:v1"), HashSet::from(["my-dev".to_string(), "mod-dev".to_string()]))]),
            call_book: CallBook::default(),
            _g,
        };
        for m in ["me", "mod", "mod2", "adm", "mem"] {
            w.state().members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        w.role("mod", MemberRole::Moderator);
        w.role("mod2", MemberRole::Moderator);
        w.role("adm", MemberRole::Admin);
        for (dev, master) in [("my-dev", "me"), ("my-phone", "me"), ("mod-dev", "mod"), ("mod2-dev", "mod2"), ("adm-dev", "adm"), ("mem-dev", "mem")] {
            resolver::update(dev, master);
        }
        w.book.on_seated(BEGAN);
        w
    }

    fn state(&mut self) -> &mut ServerState {
        self.states.get_mut(SID).unwrap()
    }

    fn role(&mut self, m: &str, role: MemberRole) {
        let reg = AdminLwwReg::new(role.clone(), HlcTimestamp::zero("own"), role.priority());
        let state = self.state();
        state.roles.insert(m.into(), reg);
        assert_eq!(state.get_role(m), role, "precondition");
    }

    fn ask_at(&self, sender: &str, from: &str, to: &str, now: Instant) -> Option<&'static str> {
        self.asked(SID, sender, from, to, BEGAN + 1, now)
    }

    fn asked(&self, sid: &str, sender: &str, from: &str, to: &str, sealed_ms: i64, now: Instant) -> Option<&'static str> {
        let here = Here { server_states: &self.states, participants: &self.participants, call_book: &self.call_book, local_master: "me", device_peer_id: "my-dev" };
        refusal(&self.book, &here, &Ask { server_id: sid, from, to, sender, sealed_ms, now_ms: BEGAN + 1_000 }, now)
    }

    fn ask(&self, sender: &str, from: &str, to: &str) -> Option<&'static str> {
        self.ask_at(sender, from, to, Instant::now())
    }
}

impl Drop for World {
    fn drop(&mut self) {
        resolver::clear_all();
        crate::node::blocklist::clear_for_test();
    }
}

#[test]
fn vmove_a_moderators_move_stands_and_each_other_sender_is_refused() {
    let mut w = World::new();
    for ok in ["mod-dev", "adm-dev"] {
        assert_eq!(w.ask(ok, "v1", "v2"), None, "control: {ok}");
    }
    for (sender, why) in [("mem-dev", "a plain member"), ("stranger", "nobody we know"), ("my-phone", "our own other device")] {
        assert_eq!(w.ask(sender, "v1", "v2"), Some("may not move this member"), "{why}");
    }
    w.role("me", MemberRole::Moderator);
    assert_eq!(w.ask("mod-dev", "v1", "v2"), None, "the same rank");
    w.role("me", MemberRole::Admin);
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("may not move this member"), "a higher rank is out of reach");
}

#[test]
fn vmove_a_device_its_roster_dropped_and_a_bare_master_move_nobody() {
    let w = World::new();
    resolver::mark_revoked(&["mod-dev".to_string()]);
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("a device its roster does not count"));
    resolver::note_roster("mod2");
    assert!(resolver::is_bare_master("mod2"), "precondition: an id only the master key logs in as");
    assert_eq!(w.ask("mod2", "v1", "v2"), Some("a device its roster does not count"));
}

/// Judged by the fold as it stands now: a kick, a ban or a demotion counts at once.
#[test]
fn vmove_power_ends_with_the_membership_or_the_rank() {
    let mut w = World::new();
    w.role("mod", MemberRole::Member);
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("may not move this member"), "demoted");
    w.state().members.remove("mod2");
    assert_eq!(w.state().get_role("mod2"), MemberRole::Moderator, "precondition: its role register stands");
    assert_eq!(w.ask("mod2-dev", "v1", "v2"), Some("may not move this member"), "no longer a member");
}

#[test]
fn vmove_only_the_room_we_sit_in_now_and_only_with_one_seat() {
    let mut w = World::new();
    assert_eq!(w.ask("mod-dev", "v2", "staff"), Some("we do not sit in that room"));
    assert_eq!(w.ask("mod-dev", "v1", "v1"), Some("the same room"));
    w.participants.insert("other:v9".into(), HashSet::from(["my-dev".to_string()]));
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("we do not sit in that room"), "two seats: no one's word is acted on");
    w.participants.clear();
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("we do not sit in that room"), "no seat");
    // A sibling of ours sits there: its seat is not this device's.
    w.participants.insert(format!("{SID}:v1"), HashSet::from(["my-phone".to_string()]));
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("we do not sit in that room"));
}

#[test]
fn vmove_a_meeting_an_unknown_server_and_a_call_are_left_alone() {
    let mut w = World::new();
    let now = Instant::now();
    assert_eq!(w.asked("conf:x", "mod-dev", "main", "v2", BEGAN + 1, now), Some("a meeting has no other room"));
    assert_eq!(w.asked("nope", "mod-dev", "v1", "v2", BEGAN + 1, now), Some("a server we do not hold"));
    w.call_book.set_own(Some(CallPresence { kind: "call".into(), with: "x".into(), channel: String::new(), started_ms: 0 }));
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("we are in a call"));
    w.call_book.set_own(Some(CallPresence { kind: "voice".into(), with: SID.into(), channel: "v1".into(), started_ms: 0 }));
    assert_eq!(w.ask("mod-dev", "v1", "v2"), None, "control: sitting in the voice room itself");
}

#[test]
fn vmove_the_mover_sees_both_rooms_and_we_may_sit_in_the_new_one() {
    let mut w = World::new();
    assert_eq!(w.ask("mod-dev", "v1", "staff"), Some("cannot see the channel"), "a room we cannot see");
    assert_eq!(w.ask("mod-dev", "v1", "text"), Some("not a voice channel"));
    assert_eq!(w.ask("mod-dev", "v1", "nope"), Some("the mover cannot see both rooms"));
    w.role("me", MemberRole::Moderator);
    assert_eq!(w.ask("mod-dev", "v1", "staff"), None, "control");
    for hidden in ["v1", "v2"] {
        let was = std::mem::replace(&mut w.state().channels.get_mut(hidden).unwrap().visibility, ChannelVisibility::AdminPlus);
        assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("the mover cannot see both rooms"), "{hidden}");
        w.state().channels.get_mut(hidden).unwrap().visibility = was;
    }
}

#[test]
fn vmove_a_blocked_mover_moves_nobody() {
    let w = World::new();
    crate::node::blocklist::block("mod");
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("the mover is blocked"));
    assert_eq!(w.ask("adm-dev", "v1", "v2"), None, "control");
}

/// The relay may hold a frame back: one sealed for an earlier visit to this room is over.
#[test]
fn vmove_one_sealed_before_we_sat_down_is_over() {
    let mut w = World::new();
    let now = Instant::now();
    for old in [BEGAN - 1, BEGAN] {
        assert_eq!(w.asked(SID, "mod-dev", "v1", "v2", old, now), Some("sent before we sat down"));
    }
    w.book.on_seated(BEGAN + 500);
    assert_eq!(w.asked(SID, "mod-dev", "v1", "v2", BEGAN + 1, now), Some("sent before we sat down"));
    w.book = MoveBook::default();
    assert_eq!(w.ask("mod-dev", "v1", "v2"), Some("sent before we sat down"), "a seat of an unknown age");
}

/// Held back, or replayed on a resumed session, while we sat still: a minute is the end of it.
#[test]
fn vmove_one_older_than_a_minute_is_over() {
    let w = World::new();
    let here = || Here { server_states: &w.states, participants: &w.participants, call_book: &w.call_book, local_master: "me", device_peer_id: "my-dev" };
    let sealed_ms = BEGAN + 1;
    let at = |now_ms: i64| {
        refusal(&w.book, &here(), &Ask { server_id: SID, from: "v1", to: "v2", sender: "mod-dev", sealed_ms, now_ms }, Instant::now())
    };
    assert_eq!(at(sealed_ms + 60_000), None, "the clocks of two people differ");
    assert_eq!(at(sealed_ms - 20_000), None, "the mover's clock runs ahead");
    assert_eq!(at(sealed_ms + 60_001), Some("sent too long ago"));
}

#[test]
fn vmove_one_move_at_a_time_until_the_seat_changes_or_the_app_gave_up() {
    let mut w = World::new();
    let now = Instant::now();
    w.book.note_passed(SID, "mod", now);
    assert_eq!(w.ask_at("adm-dev", "v1", "v2", now), Some("another move is under way"));
    assert_eq!(w.ask_at("adm-dev", "v1", "v2", now + PENDING_TTL), None);
    w.book.on_seated(BEGAN);
    assert_eq!(w.ask_at("adm-dev", "v1", "v2", now), None, "we sat down: the next may come");
}

#[test]
fn vmove_five_a_minute_in_a_server_two_by_one_mover() {
    let mut w = World::new();
    let now = Instant::now();
    for i in 0..2 {
        assert_eq!(w.ask_at("mod-dev", "v1", "v2", now), None, "{i}");
        w.book.note_passed(SID, "mod", now);
        w.book.on_seated(BEGAN);
    }
    assert_eq!(w.ask_at("mod-dev", "v1", "v2", now), Some("too many moves by this person"));
    assert_eq!(w.ask_at("adm-dev", "v1", "v2", now), None, "control: another mover");
    for m in ["a", "b", "c"] {
        w.book.note_passed(SID, m, now);
        w.book.on_seated(BEGAN);
    }
    assert_eq!(w.ask_at("adm-dev", "v1", "v2", now), Some("too many moves in this server"));
    assert_eq!(w.ask_at("mod-dev", "v1", "v2", now + MINUTE), None, "a minute later");
}

#[test]
fn vmove_going_back_refuses_that_mover_for_ten_minutes_through_a_lost_session() {
    let mut w = World::new();
    let now = Instant::now();
    w.book.refuse("mod", now);
    let mut seats = crate::node::voice_seats::SeatBook::default();
    seats.moves = std::mem::take(&mut w.book);
    seats.on_session_lost();
    w.book = std::mem::take(&mut seats.moves);
    assert_eq!(w.ask_at("mod-dev", "v1", "v2", now + REFUSED_FOR - Duration::from_secs(1)), Some("the person went back on this mover"));
    assert_eq!(w.ask_at("adm-dev", "v1", "v2", now), None, "another mover");
    assert_eq!(w.ask_at("mod-dev", "v1", "v2", now + REFUSED_FOR), None);
}

#[test]
fn vmove_a_join_names_every_other_seat_of_ours() {
    let seat = |key: &str, who: &str| (key.to_string(), HashSet::from([who.to_string()]));
    let p: Participants = [seat("srv:v1", "my-dev"), seat("srv:v2", "my-dev"), seat("conf:x:main", "me"), seat("srv:v3", "other")].into();
    let mut got = other_seats(&p, "me", "my-dev", "srv", "v2");
    got.sort();
    assert_eq!(got, [("conf:x".to_string(), "main".to_string()), ("srv".to_string(), "v1".to_string())]);
}

/// The mover's side asks the same question before it sends.
#[test]
fn vmove_nothing_leaves_for_a_move_that_cannot_work() {
    let w = World::new();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut go = |us: &str, from: &str, to: &str, device: &str| {
        send(&tx, &w.states, &w.participants, us, SID.into(), from.into(), to.into(), device);
        rx.try_recv().ok()
    };
    for (us, from, to, device) in [("mem", "v1", "v2", "my-dev"), ("mod", "v1", "staff", "my-dev"), ("mod", "v2", "v1", "my-dev"), ("mod", "v1", "v2", "mod-dev"), ("mod", "v1", "v1", "my-dev")] {
        assert!(go(us, from, to, device).is_none(), "{us} {from} {to} {device}");
    }
    let Some(WsCommand::Carry { device, room, json, no_session, .. }) = go("mod", "v1", "v2", "my-dev") else { panic!("control: nothing was sent") };
    assert_eq!((device.as_str(), room.as_deref(), no_session), ("my-dev", Some(SID), super::super::olm_lane::NoSession::Drop));
    assert!(json.contains("vc_move"), "{json}");
}

/// The whole way in: a move that stands reaches the app once and counts, one into a room
/// this device hides does not, and neither says anything to the mover.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // the resolver is process-global
async fn vmove_only_a_move_that_stands_reaches_the_app() {
    let mut w = World::new();
    let dir = crate::test_tmp::tempdir().unwrap();
    let (path, pass) = (dir.path().join("m.db").to_string_lossy().into_owned(), "ab".repeat(32));
    let _st = crate::storage::MessageStore::open(&path, &pass).unwrap();
    let nsfw = AdminLwwReg::new("true".to_string(), HlcTimestamp::zero(""), 0);
    w.state().settings.insert(crate::crdt::limits::nsfw_key("v2"), nsfw);
    let (tx, mut rx) = mpsc::channel(8);
    let mut third = w.state().channels["v2"].clone();
    third.channel_id = "v3".into();
    w.state().channels.insert("v3".into(), third);
    for (to, passes) in [("v2", false), ("v3", true), ("v3", false)] {
        let here = Here { server_states: &w.states, participants: &w.participants, call_book: &w.call_book, local_master: "me", device_peer_id: "my-dev" };
        let ask = Ask { server_id: SID, from: "v1", to, sender: "mod-dev", sealed_ms: BEGAN + 1, now_ms: BEGAN + 2 };
        hear(&mut w.book, here, ask, &tx, &path, &pass).await;
        match rx.try_recv() {
            Ok(NetworkEvent::VoiceMoveAsked { server_id, from, to: there, by }) => {
                assert!(passes, "{to} reached the app");
                assert_eq!((server_id.as_str(), from.as_str(), there.as_str(), by.as_str()), (SID, "v1", to, "mod"));
            }
            _ => assert!(!passes, "{to} never reached the app"),
        }
    }
}
