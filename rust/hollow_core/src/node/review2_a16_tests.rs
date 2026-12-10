//! Ask first (who founds a group nobody holds), from the second hostile review of a16
//! a-ownseat: presence that lists nobody yet, one device speaking for its sibling, a
//! holder's refusal, seat claims that never seat, multi-device targets, and a pass over
//! many members.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::crdt::admin_lww::AdminLwwReg;
use crate::crdt::hlc::HlcTimestamp;
use crate::crdt::operations::MemberRole;
use crate::crdt::server_state::{ChannelVisibility, MemberInfo, ServerState};
use crate::crypto::{LeafIdentity, MlsManager};
use crate::identity::native_identity::NativeKeypair;
use super::mls_authority::{founding_on_key_package, FoundOn};
use super::standing::{package_tag, KpOutcome, LeadBook, HOLD_PASSES, WALK_STEP};

type Peers = HashMap<String, HashSet<String>>;

fn kp(b: u8) -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[b; 32])
}

fn sid(tag: &str) -> String {
    format!("{tag:0>40}")
}

fn rooms(room: &str, peers: &[&str]) -> Peers {
    [(room.to_string(), peers.iter().map(|p| p.to_string()).collect())].into()
}

fn member(state: &mut ServerState, m: &str, role: Option<MemberRole>) {
    state.members.insert(m.to_string(), MemberInfo { peer_id: m.to_string(), display_name: m.to_string() });
    if let Some(role) = role {
        state.roles.insert(m.to_string(), AdminLwwReg::new(role, HlcTimestamp::zero("a"), 3));
    }
}

async fn as_node<T>(away: bool, f: impl FnOnce() -> T) -> T {
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(away));
    super::ws_client::with_test_away(flag, async move { f() }).await
}

fn store(tag: &str) -> (crate::test_tmp::TestDir, crate::crypto::CryptoStore) {
    let tmp = crate::test_tmp::tempdir().unwrap();
    let db = tmp.path().join(format!("{tag}.db")).to_str().unwrap().to_string();
    let pass = "cd".repeat(32);
    crate::storage::MessageStore::open(&db, &pass).unwrap();
    let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
    (tmp, store)
}

/// F1: an empty presence view (a launch before the relay answers, a lost session:
/// `SessionLost` clears `ws_room_peers`) is no proof that nobody is online. A member
/// device holding no copy of a restricted channel's subgroup founds one only once this
/// relay session listed the server room.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn review2_a16_a_device_that_sees_nobody_yet_founds_no_subgroup() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let sid = sid("b2e1");
    let (o_dev, o_master, j_dev, j_master) = (kp(141), kp(142), kp(143), kp(144));
    let (od, om, jd, jm) = (o_dev.peer_id(), o_master.peer_id(), j_dev.peer_id(), j_master.peer_id());
    super::resolver::update_many(&om, [od.as_str()]);
    super::resolver::update_many(&jm, [jd.as_str()]);
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    member(&mut state, &jm, Some(MemberRole::Moderator));
    for channel in state.channels.values_mut() {
        channel.visibility = ChannelVisibility::ModeratorPlus;
    }
    let cid = state.subgroup_channel_ids()[0].clone();
    let group = crate::crypto::subgroup_id(&sid, &cid);
    let states = HashMap::from([(sid.clone(), state)]);
    let mut mls = MlsManager::new(&j_dev, &j_master).unwrap();
    let (_tmp, store) = store("b2e1");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let tick = |mls: &mut MlsManager, peers: &Peers| {
        let (mut kps, mut rms, mut asked) = (HashMap::new(), HashMap::new(), HashMap::new());
        super::crypto_handler::tend_own_subgroups(mls, &store, &tx, peers, &states, &mut kps, &mut rms, &HashMap::new(), &mut asked, &jm);
    };
    mls.lead.list_room(&sid, true);
    as_node(false, || tick(&mut mls, &rooms(&sid, &[&od, &jd]))).await;
    assert!(!mls.has_group(&group), "precondition: with the owner in sight J leaves the subgroup to it");
    // The session is lost (or the app just started): no presence list yet.
    mls.lead.forget_listings();
    as_node(false, || tick(&mut mls, &HashMap::new())).await;
    let founded_unlisted = mls.has_group(&group);
    // Listed, with truly nobody else online: J founds it.
    mls.lead.list_room(&sid, true);
    as_node(false, || tick(&mut mls, &rooms(&sid, &[&jd]))).await;
    let founded_listed = mls.has_group(&group);
    super::resolver::clear_all();
    assert!(!founded_unlisted, "J founded its own copy of {group} on a tick where it could see nobody: the owner's copy and J's fork");
    assert!(founded_listed, "a listed room with nobody else in it has nobody to ask");
}

/// F1 in the verdict a device of ours reads: no sibling seen before the room is listed
/// proves none is online, so no device of ours founds; a hidden member (a door room it
/// proves no door of) lists nothing either.
#[test]
fn an_unlisted_room_gives_no_founding_verdict() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let (dev, master) = (kp(131), kp(132));
    let (d, m) = (dev.peer_id(), master.peer_id());
    super::resolver::update_many(&m, [d.as_str()]);
    let mls = MlsManager::new(&dev, &master).unwrap();
    let sid = sid("b2e0");
    let group = crate::crypto::subgroup_id(&sid, "c");
    let alone = rooms(&sid, &[&d]);
    let unlisted = super::mls_authority::may_found_group(&mls, &group, &m, &alone);
    mls.lead.list_room(&sid, true);
    let listed = super::mls_authority::may_found_group(&mls, &group, &m, &alone);
    mls.lead.list_room(&sid, false);
    let hidden = super::mls_authority::may_found_group(&mls, &group, &m, &alone);
    // A Legacy server has no walk, yet an unlisted room still holds its founding.
    let legacy = ServerState::new("legacy_srv".into(), "s".into(), m.clone());
    let legacy_group = crate::crypto::subgroup_id("legacy_srv", "c");
    let legacy_alone = rooms("legacy_srv", &[&d]);
    let waits_unlisted = super::crypto_handler::founding_waits_on_members(&mls, &legacy, &legacy_group, &m, &legacy_alone);
    mls.lead.list_room("legacy_srv", true);
    let waits_listed = super::crypto_handler::founding_waits_on_members(&mls, &legacy, &legacy_group, &m, &legacy_alone);
    super::resolver::clear_all();
    assert!(waits_unlisted, "a founding went ahead before this session listed the room");
    assert!(!waits_listed, "precondition: a listed Legacy server founds without a walk");
    assert!(!unlisted, "a device founded before this session listed the room");
    assert!(listed, "precondition: listed and alone, it founds");
    assert!(!hidden, "a room the relay hides from us lists nobody");
}

/// F2: one leafless device of a member never takes the whole member out of the owner's
/// ask first: its online sibling may hold the server group. The member leaves the order
/// only once every online device of it asked us.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn review2_a16_one_leafless_device_never_speaks_for_its_sibling_holding_the_group() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let sid = sid("b2e2");
    let (o_dev, o_master) = (kp(151), kp(152));
    let (od, om) = (o_dev.peer_id(), o_master.peer_id());
    let (m1, m2, mm) = (kp(153).peer_id(), kp(154).peer_id(), kp(155).peer_id());
    let (nd, nm) = (kp(156).peer_id(), kp(157).peer_id());
    super::resolver::update_many(&om, [od.as_str()]);
    super::resolver::update_many(&mm, [m1.as_str(), m2.as_str()]);
    super::resolver::update_many(&nm, [nd.as_str()]);
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    member(&mut state, &mm, None);
    member(&mut state, &nm, None);
    let mls = MlsManager::new(&o_dev, &o_master).unwrap();
    mls.lead.list_room(&sid, true);
    let judge = |mls: &MlsManager, device: &str, master: &str, online: &Peers| {
        let leaf = LeafIdentity { device: device.to_string(), master: master.to_string() };
        founding_on_key_package(mls, &state, &sid, None, &leaf, false, &om, online)
    };
    // N asks: M (whose m1 may hold the group) is still waited on.
    let from_n = judge(&mls, &nd, &nm, &rooms(&sid, &[&od, &m1, &m2, &nd]));
    // Only M online: its leafless m2 asks, its m1 may hold the group.
    let fresh = MlsManager::new(&o_dev, &o_master).unwrap();
    fresh.lead.list_room(&sid, true);
    let only_m = rooms(&sid, &[&od, &m1, &m2]);
    let from_m2 = judge(&fresh, &m2, &mm, &only_m);
    // Then m1 asks too: no device of M holds it.
    let from_m1 = judge(&fresh, &m1, &mm, &only_m);
    super::resolver::clear_all();
    assert_eq!(from_n, FoundOn::AsksFirst, "precondition: an asker never speaks for another member");
    assert_eq!(
        from_m2,
        FoundOn::AsksFirst,
        "m2 asked us for a leaf, so the owner founds at once though m2's sibling m1, online, was never asked and may hold the group",
    );
    assert_eq!(from_m1, FoundOn::Found, "every online device of M asked us: nobody left to ask");
}

/// F2: a master heard in the group (an MLS frame, a commit, a seat claim) holds a copy:
/// its devices' earlier asks no longer take it out of the order.
#[test]
fn a_master_heard_in_the_group_is_asked_again_though_its_devices_asked_us() {
    let book = LeadBook::default();
    let targets = vec![("m".to_string(), vec!["m1".to_string()])];
    book.note_seatless("g", "m1", "m");
    assert!(book.unseatless("g", &targets).is_empty(), "precondition: m's one device asked us");
    book.heard("g", "m");
    assert_eq!(book.unseatless("g", &targets), vec!["m".to_string()], "m was heard in the group, yet its old ask still speaks for it");
    book.note_seatless("g", "m1", "m");
    book.note_walk_ask("g", "m", vec!["m1".into()], b"p".to_vec(), false, 1);
    book.note_ack("g", "m1", &package_tag(b"p"), KpOutcome::Commit);
    assert_eq!(book.unseatless("g", &targets), vec!["m".to_string()], "m claimed a seat, yet its old ask still speaks for it");
    book.note_seatless("h", "m1", "m");
    book.heard("g", "m");
    assert!(book.unseatless("h", &targets).is_empty(), "being heard in one group says nothing of another");
}

/// F3: a device holding the group that refuses a member's package acks Holds, never
/// Cannot ("no copy here"), which the asker's ask first would found on. A sender the
/// server does not count learns nothing of our copy.
#[test]
fn a_holder_refusing_a_package_says_it_holds_the_group() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let (dev, master) = (kp(181), kp(182));
    let om = master.peer_id();
    let sid = sid("b2e3");
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    member(&mut state, "mem", None);
    let mut mls = MlsManager::new(&dev, &master).unwrap();
    let mem = LeafIdentity { device: "mem-d".into(), master: "mem".into() };
    let stranger = LeafIdentity { device: "x-d".into(), master: "x".into() };
    let without = super::mls_authority::refusal_outcome(Some(&mls), &state, &sid, &mem);
    mls.create_group(&sid).unwrap();
    let holding = super::mls_authority::refusal_outcome(Some(&mls), &state, &sid, &mem);
    let to_stranger = super::mls_authority::refusal_outcome(Some(&mls), &state, &sid, &stranger);
    super::resolver::clear_all();
    assert_eq!(without, KpOutcome::Cannot, "precondition: no copy here");
    assert_eq!(holding, KpOutcome::Holds, "a holder told a member it holds no copy");
    assert_eq!(to_stranger, KpOutcome::Cannot, "a stranger learned that we hold the group");
}

/// F3, the asker's side: Holds holds its founding as a seat claim does, but the walk of
/// one target at a time steps on, since that holder will not seat it now.
#[test]
fn a_holds_answer_holds_the_founding_and_steps_the_walk() {
    let book = LeadBook::default();
    let order = vec!["m".to_string()];
    book.note_walk_ask("g", "m", vec!["m1".into()], b"p".to_vec(), false, 1);
    assert!(book.note_ack("g", "m1", &package_tag(b"p"), KpOutcome::Holds));
    assert!(!book.nobody_seats("g", &order), "a holder's refusal let us found a second copy");
    assert!(book.walk_step_due("g"), "a holder that cannot seat us now holds the walk on it");
}

/// F3: the KeyPackage arm of a device holding the group never acks Cannot: its
/// membership refusal goes through `refusal_outcome`, and a non-coordinator that sends
/// no forward says Holds.
#[test]
fn the_key_package_arm_never_tells_an_asker_a_holder_has_no_copy() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/node/swarm.rs")).unwrap().replace("\r\n", "\n");
    let start = src.find("HavenMessage::MlsKeyPackage { server_id, key_package, channel_id: kp_channel_id } => {").expect("KeyPackage arm");
    let end = start + src[start..].find("HavenMessage::MlsWelcome {").expect("Welcome arm");
    let arm = &src[start..end];
    let hold = arm.find("if let crate::crypto::Verdict::Hold(why) = rules.membership(&sender_leaf.master").expect("membership gate");
    let hold_block = &arm[hold..hold + arm[hold..].find("return;").expect("its return")];
    assert!(hold_block.contains("mls_authority::refusal_outcome("), "the membership refusal acks without asking whether we hold the group");
    let skip = arm.find("Not MLS coordinator for {group_key}").expect("non-coordinator branch");
    let skip_block = &arm[skip..skip + arm[skip..].find("return;").expect("its return")];
    assert!(!skip_block.contains("KpOutcome::Cannot"), "a holder that is no coordinator acks Cannot");
    assert!(skip_block.contains("KpOutcome::Holds"), "a holder that sends no forward says nothing of its copy");
}

/// F4: a target's Commit (or Forwarded) ack holds the founding for its pass, and nothing
/// checked that a Welcome ever followed. Seat claims hold a founding for at most
/// [`HOLD_PASSES`] passes, whoever makes them.
#[test]
fn review2_a16_a_seat_claim_no_welcome_follows_holds_the_founding_only_for_a_while() {
    let book = LeadBook::default();
    let order = vec!["m".to_string()];
    for pass in 0u8..6 {
        let pkg = vec![pass; 8];
        book.note_walk_ask("g", "m", vec!["m1".into()], pkg.clone(), pass > 0, 1);
        assert!(book.note_ack("g", "m1", &package_tag(&pkg), KpOutcome::Commit), "precondition: the ack counts");
    }
    assert!(
        book.nobody_seats("g", &order),
        "six passes in a row one member claimed it seats us and no Welcome came, yet the founding still waits on it",
    );
}

/// F4, per target: a member whose seat claims came to nothing twice (no Welcome within
/// `ASKED_WINDOW`) counts as silent from then on, before the cap on all claims.
#[test]
fn a_member_whose_seat_claims_came_to_nothing_twice_counts_as_silent() {
    let book = LeadBook::default();
    let order = vec!["m".to_string()];
    let gap = super::mls_authority::ASKED_WINDOW + Duration::from_secs(10);
    let t0 = Instant::now();
    let pass = |n: u32| {
        let at = t0 + gap * n;
        let pkg = vec![n as u8; 8];
        book.note_walk_ask_at("g", "m", vec!["m1".into()], pkg.clone(), n > 0, 1, at);
        book.note_ack_at("g", "m1", &package_tag(&pkg), KpOutcome::Commit, at);
        at
    };
    let at = pass(0);
    assert!(!book.nobody_seats_at("g", &order, at), "a fresh claim holds the founding");
    let at = pass(1);
    assert!(!book.nobody_seats_at("g", &order, at), "one claim came to nothing: the next still holds");
    let at = pass(2);
    const _: () = assert!(2 < HOLD_PASSES, "the cap on all claims would end this, not the per-member rule");
    assert!(book.nobody_seats_at("g", &order, at), "two claims came to nothing, yet the third holds the founding");
}

/// F4, the cap: members taking turns to claim (each only twice, nothing ever seating
/// us) hold the founding no more than [`HOLD_PASSES`] passes.
#[test]
fn members_taking_turns_to_claim_a_seat_hold_the_founding_at_most_a_few_passes() {
    let book = LeadBook::default();
    let order: Vec<String> = ["a", "b", "c", "d"].iter().map(|m| m.to_string()).collect();
    let mut founds_at = None;
    for pass in 0u32..8 {
        let pkg = vec![pass as u8; 8];
        let claimer = order[(pass as usize / 2) % order.len()].clone();
        for (k, m) in order.iter().enumerate() {
            book.note_walk_ask("g", m, vec![format!("{m}-d")], pkg.clone(), pass > 0 && k == 0, 1);
            let outcome = if *m == claimer { KpOutcome::Commit } else { KpOutcome::Cannot };
            book.note_ack("g", &format!("{m}-d"), &package_tag(&pkg), outcome);
        }
        if founds_at.is_none() && book.nobody_seats("g", &order) {
            founds_at = Some(pass);
        }
    }
    assert!(founds_at.is_some_and(|p| p <= HOLD_PASSES + 1), "claims taking turns held the founding until pass {founds_at:?}");
}

/// F5: a target with two online devices is never stepped past on one device's Cannot
/// while the other may still answer; a sibling's Commit after the step still counts.
#[test]
fn review2_a16_one_devices_cannot_never_steps_past_a_sibling_still_answering() {
    let book = LeadBook::default();
    let order = vec!["m".to_string()];
    let started = Instant::now();
    book.note_walk_ask("g", "m", vec!["m1".into(), "m2".into()], b"pkg".to_vec(), false, 1);
    book.note_ack("g", "m2", &package_tag(b"pkg"), KpOutcome::Cannot);
    let step_due = book.walk_step_due("g");
    let founds = book.nobody_seats_at("g", &order, started);
    assert!(!step_due, "m2's Cannot stepped the walk past m1 before m1 could answer");
    assert!(!founds, "m2's Cannot lets us found though m1, online and maybe holding the group, never answered");
}

/// F5: the answers of a pass are kept per device: a late claim from a target the walk
/// already stepped past still holds the founding, and a target steps at once only when
/// every device of it said Cannot.
#[test]
fn a_late_claim_from_an_earlier_target_still_holds_the_founding() {
    let tag = package_tag(b"pkg");
    let order = vec!["m".to_string(), "n".to_string()];
    let book = LeadBook::default();
    book.note_walk_ask("g", "m", vec!["m1".into(), "m2".into()], b"pkg".to_vec(), false, 1);
    book.note_ack("g", "m2", &tag, KpOutcome::Cannot);
    book.note_ack("g", "m1", &tag, KpOutcome::Cannot);
    assert!(book.walk_step_due("g"), "every device of m said Cannot: step on");
    book.note_walk_ask("g", "n", vec!["n1".into()], b"pkg".to_vec(), false, 1);
    book.note_ack("g", "n1", &tag, KpOutcome::Cannot);
    assert!(book.nobody_seats("g", &order), "precondition: everyone said Cannot");
    let late = LeadBook::default();
    late.note_walk_ask("g", "m", vec!["m1".into(), "m2".into()], b"pkg".to_vec(), false, 1);
    late.note_ack("g", "m2", &tag, KpOutcome::Cannot);
    late.note_walk_ask("g", "n", vec!["n1".into()], b"pkg".to_vec(), false, 1);
    late.note_ack("g", "n1", &tag, KpOutcome::Cannot);
    assert!(late.note_ack("g", "m1", &tag, KpOutcome::Commit), "m1's answer to this pass was dropped once the walk moved on");
    assert!(!late.nobody_seats("g", &order), "m1 took our package after the step, yet we found");
    late.note_ack("g", "m1", &tag, KpOutcome::Cannot);
    assert!(!late.nobody_seats("g", &order), "a later Cannot from the same device took back its seat claim");
    let deaf = LeadBook::default();
    deaf.note_walk_ask("g", "m", vec!["m1".into()], b"pkg".to_vec(), false, 1);
    assert!(!deaf.note_ack("g", "x1", &tag, KpOutcome::Commit), "a device we never asked answered for the pass");
    assert!(!deaf.note_ack("g", "m1", &package_tag(b"other"), KpOutcome::Commit), "an answer for another package counted");
}

/// F6: one pass sends its one package to every online qualifier in the same tick (the
/// same bytes everywhere, so no double seat), and the next pass begins only once each
/// answered or [`WALK_STEP`] passed.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn review2_a16_a_walk_pass_over_many_members_is_not_one_member_per_tick() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let sid = sid("b2e5");
    let (o_dev, o_master) = (kp(161), kp(162));
    let (od, om) = (o_dev.peer_id(), o_master.peer_id());
    super::resolver::update_many(&om, [od.as_str()]);
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    let mut devices = vec![od.clone()];
    for n in 0u8..20 {
        let (d, m) = (kp(170 + 2 * n).peer_id(), kp(171 + 2 * n).peer_id());
        super::resolver::update_many(&m, [d.as_str()]);
        member(&mut state, &m, Some(MemberRole::Admin));
        devices.push(d);
    }
    for channel in state.channels.values_mut() {
        channel.visibility = ChannelVisibility::AdminPlus;
    }
    let cid = state.subgroup_channel_ids()[0].clone();
    let group = crate::crypto::subgroup_id(&sid, &cid);
    let states = HashMap::from([(sid.clone(), state)]);
    let online = rooms(&sid, &devices.iter().map(String::as_str).collect::<Vec<_>>());
    let mut mls = MlsManager::new(&o_dev, &o_master).unwrap();
    mls.lead.list_room(&sid, true);
    let (_tmp, store) = store("b2e5");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (mut kps, mut rms, mut asked) = (HashMap::new(), HashMap::new(), HashMap::new());
    as_node(false, || {
        super::crypto_handler::tend_own_subgroups(&mut mls, &store, &tx, &online, &states, &mut kps, &mut rms, &HashMap::new(), &mut asked, &om)
    })
    .await;
    let reached = mls.lead.walk_asked(&group).len();
    // The next tick, every target still within its step: no second pass, no new package.
    asked.clear();
    as_node(false, || {
        super::crypto_handler::tend_own_subgroups(&mut mls, &store, &tx, &online, &states, &mut kps, &mut rms, &HashMap::new(), &mut asked, &om)
    })
    .await;
    let restarted = asked.contains_key(&group);
    let founded = mls.has_group(&group);
    super::resolver::clear_all();
    assert!(reached >= 20, "one batch tick asked {reached} of the 20 online qualifiers: a pass takes 20 ticks or more before the founding");
    assert!(!restarted, "a second pass began before the first one's targets could answer");
    assert!(!founded, "the device founded while every target of its pass might still answer");
    assert!(WALK_STEP > Duration::from_secs(2), "precondition: a batch tick is shorter than a step");
}

/// F6: a pass asking every target at once judges the targets it froze when it began
/// and steps (a new pass may begin) once each answered or waited [`WALK_STEP`].
#[test]
fn a_pass_asking_everyone_at_once_is_done_when_each_target_answered() {
    let book = LeadBook::default();
    let tag = package_tag(b"p");
    let order = vec!["a".to_string(), "b".to_string()];
    book.begin_walk_pass("g", order.clone(), b"p".to_vec(), 1);
    let (first, _) = book.next_walk_targets("g", 1).unwrap();
    assert_eq!(first, vec!["a".to_string()]);
    book.note_walk_reach("g", "a", vec!["a-d".into()]);
    assert!(book.walk_step_due("g") && book.walk_pending("g"), "b is still to be sent to on the next tick");
    book.note_ack("g", "a-d", &tag, KpOutcome::Cannot);
    assert!(!book.nobody_seats("g", &order), "b was never asked");
    let (rest, _) = book.next_walk_targets("g", 8).unwrap();
    assert_eq!(rest, vec!["b".to_string()]);
    book.note_walk_reach("g", "b", vec!["b-d".into()]);
    assert!(!book.walk_pass_done("g") && !book.walk_step_due("g"), "b may still answer");
    assert!(!book.nobody_seats("g", &order), "b may still answer");
    let arrived = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    book.note_ack("g", "b-d", &tag, KpOutcome::Cannot);
    assert!(book.walk_pass_done("g") && book.walk_step_due("g"));
    assert!(book.nobody_seats("g", &arrived), "a member arriving after the pass began holds it");
    let silent = LeadBook::default();
    silent.begin_walk_pass("g", order.clone(), b"p".to_vec(), 1);
    silent.next_walk_targets("g", 8).unwrap();
    silent.note_walk_reach("g", "a", vec!["a-d".into()]);
    silent.note_walk_reach("g", "b", vec!["b-d".into()]);
    silent.note_ack("g", "a-d", &tag, KpOutcome::Cannot);
    let later = Instant::now() + WALK_STEP;
    assert!(!silent.nobody_seats_at("g", &order, later), "a silent target in the only pass");
    // An earlier target of the pass still unanswered holds it, whoever answered last.
    let first_waits = LeadBook::default();
    first_waits.begin_walk_pass("g", order.clone(), b"p".to_vec(), 1);
    first_waits.next_walk_targets("g", 8).unwrap();
    first_waits.note_walk_reach("g", "a", vec!["a-d".into()]);
    first_waits.note_walk_reach("g", "b", vec!["b-d".into()]);
    first_waits.note_ack("g", "b-d", &tag, KpOutcome::Cannot);
    assert!(!first_waits.nobody_seats("g", &order), "a may still answer, yet b's Cannot founds");
    // A target that took the package: no new pass until the ordinary re-ask.
    let took = LeadBook::default();
    took.begin_walk_pass("g", vec!["a".into()], b"p".to_vec(), 1);
    took.next_walk_targets("g", 8).unwrap();
    took.note_walk_reach("g", "a", vec!["a-d".into()]);
    took.note_ack("g", "a-d", &tag, KpOutcome::Commit);
    assert!(!took.walk_step_due("g"), "a seating under way, yet the walk begins a new pass");
}

/// F7: a KeyPackage from a device we refuse to seat (revoked, or a bare master id)
/// founds nothing, is never held for a founding, and marks no member seatless.
#[test]
fn a_refused_device_neither_founds_nor_waits_for_a_founding() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let sid = sid("b2e7");
    let (o_dev, o_master) = (kp(201), kp(202));
    let (od, om) = (o_dev.peer_id(), o_master.peer_id());
    let (m1, gone, mm) = (kp(203).peer_id(), kp(204).peer_id(), kp(205).peer_id());
    super::resolver::update_many(&om, [od.as_str()]);
    super::resolver::update_many(&mm, [m1.as_str(), gone.as_str()]);
    super::resolver::note_roster(&mm);
    super::resolver::mark_revoked(std::slice::from_ref(&gone));
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    member(&mut state, &mm, None);
    let mls = MlsManager::new(&o_dev, &o_master).unwrap();
    mls.lead.list_room(&sid, true);
    let online = rooms(&sid, &[&od, &m1, &gone, &mm]);
    let judge = |device: &str| {
        let leaf = LeafIdentity { device: device.to_string(), master: mm.clone() };
        founding_on_key_package(&mls, &state, &sid, None, &leaf, false, &om, &online)
    };
    let revoked = judge(&gone);
    let bare = judge(&mm);
    let counted = judge(&m1);
    super::resolver::clear_all();
    assert_eq!(revoked, FoundOn::NotHere, "a revoked device's KeyPackage was kept for the founding");
    assert_eq!(bare, FoundOn::NotHere, "a bare master id's KeyPackage was kept for the founding");
    assert_ne!(counted, FoundOn::NotHere, "precondition: a counted device of the member is judged");
}

/// F4 with no time passing: a claim holds the founding while its Welcome may still come,
/// each pass up to [`HOLD_PASSES`]; a claim past the cap counts as silence, so the
/// founding takes one more pass, as after a silent target.
#[test]
fn a_claim_holds_the_founding_until_its_welcome_had_time() {
    let book = LeadBook::default();
    let order = vec!["m".to_string()];
    let mut verdicts = Vec::new();
    for pass in 0..=HOLD_PASSES + 1 {
        let pkg = vec![pass as u8; 8];
        book.note_walk_ask("g", "m", vec!["m1".into()], pkg.clone(), pass > 0, 1);
        book.note_ack("g", "m1", &package_tag(&pkg), KpOutcome::Commit);
        verdicts.push(book.nobody_seats("g", &order));
    }
    let held = HOLD_PASSES as usize;
    assert!(verdicts[..held].iter().all(|f| !f), "a fresh claim let us found: {verdicts:?}");
    assert!(!verdicts[held], "a claim past the cap founds at once, not one pass later as silence does: {verdicts:?}");
    assert!(verdicts[held + 1], "claims past the cap still hold the founding: {verdicts:?}");
}

/// F6: the next pass of a walk asking all at once begins only once its gap ran out AND
/// every target of the last pass answered or waited [`WALK_STEP`], so a pass sent over
/// several ticks waits on its last targets.
#[test]
fn a_pass_sent_over_several_ticks_waits_on_its_last_targets() {
    let book = LeadBook::default();
    let t0 = Instant::now();
    book.begin_walk_pass("g", vec!["a".into(), "b".into()], b"p".to_vec(), 1);
    book.next_walk_targets("g", 8).unwrap();
    book.note_walk_reach_at("g", "a", vec!["a-d".into()], t0);
    let late = t0 + Duration::from_secs(4);
    book.note_walk_reach_at("g", "b", vec!["b-d".into()], late);
    let gap = t0 + super::standing::pass_gap(0) + Duration::from_millis(100);
    assert!(gap < late + WALK_STEP, "precondition: the gap ends before b's step");
    assert!(!book.walk_may_begin_pass_at("g", gap), "a new pass began while b, asked last, might still answer");
    assert!(book.walk_may_begin_pass_at("g", late + WALK_STEP), "the pass is done, yet no new one may begin");
}

/// F1 and F2 at the event loop: the listing ends with the session and with our leave,
/// a hidden member's own-only list lists nothing, and an MLS frame or commit for a group
/// we hold no copy of names its sender as a holder.
#[test]
fn the_event_loop_keeps_the_listing_and_the_holder_marks() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/node/swarm.rs")).unwrap().replace("\r\n", "\n");
    let arm = |head: &str, tail: &str| -> String {
        let start = src.find(head).unwrap_or_else(|| panic!("{head}")) + head.len();
        let end = start + src[start..].find(tail).unwrap_or_else(|| panic!("{tail}"));
        src[start..end].to_string()
    };
    let lost = arm("WsEvent::SessionLost => {", "WsEvent::");
    assert!(lost.contains("m.lead.forget_listings()"), "a lost session keeps its rooms listed");
    let left = arm("WsEvent::LeftRoom { room } => {", "WsEvent::");
    assert!(left.contains("m.lead.list_room(&room, false)"), "a room we left stays listed");
    let members = arm("WsEvent::RoomMembers { room, peers } => {", "kept_frames.release(&room);");
    assert!(members.contains("m.lead.list_room(&room, !door_rooms.is_hidden(&room))"), "a hidden member's list counts as a listing");
    let frame = arm("HavenMessage::MlsChannelMessage { server_id, body, channel_id: msg_channel_id } => {", "return;\n                }");
    assert!(frame.contains("mls_mgr.lead.heard(&group_key, &super::resolver::resolve(peer_str))"), "a frame for a group we lack names no holder");
    let commit = arm("HavenMessage::MlsCommit { server_id, commit, channel_id: cm_channel_id, epoch: cm_epoch } => {", "handle_mls_commit_frame(");
    assert!(commit.contains("mls_mgr.lead.heard(&cm_group, &super::resolver::resolve(peer_str))"), "a commit for a group we lack names no holder");
}

/// A member online only as its bare master id (G1: no device of anyone's, its frames
/// dropped) cannot seat us: it is no target of the ask first, so it neither holds the
/// founding nor costs a KeyPackage.
#[test]
fn a_member_online_only_as_its_bare_master_holds_no_founding() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let sid = sid("b2e8");
    let (o_dev, o_master) = (kp(211), kp(212));
    let (od, om) = (o_dev.peer_id(), o_master.peer_id());
    let (jd, jm, km) = (kp(213).peer_id(), kp(214).peer_id(), kp(216).peer_id());
    super::resolver::update_many(&om, [od.as_str()]);
    super::resolver::update_many(&jm, [jd.as_str()]);
    super::resolver::note_roster(&km);
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    member(&mut state, &jm, Some(MemberRole::Moderator));
    member(&mut state, &km, Some(MemberRole::Moderator));
    for channel in state.channels.values_mut() {
        channel.visibility = ChannelVisibility::ModeratorPlus;
    }
    let cid = state.subgroup_channel_ids()[0].clone();
    let group = crate::crypto::subgroup_id(&sid, &cid);
    let mls = MlsManager::new(&o_dev, &o_master).unwrap();
    mls.lead.list_room(&sid, true);
    let waits = |online: &Peers| super::crypto_handler::founding_waits_on_members(&mls, &state, &group, &om, online);
    let bare = super::resolver::is_bare_master(&km);
    let bare_only = waits(&rooms(&sid, &[&od, &km]));
    let counted = waits(&rooms(&sid, &[&od, &jd]));
    super::resolver::clear_all();
    assert!(bare, "precondition: K's id is a bare master");
    assert!(!bare_only, "a member online only as its bare master id held the founding of {group}");
    assert!(counted, "precondition: a member online on a counted device is asked first");
}

/// F5 on one device: a device that claimed a seat and then says Cannot (a second ack
/// for the same package) keeps its claim, so the walk waits for that Welcome.
#[test]
fn a_devices_later_cannot_never_takes_back_its_own_seat_claim() {
    let book = LeadBook::default();
    let pkg = b"p".to_vec();
    book.note_walk_ask("g", "m", vec!["m1".into()], pkg.clone(), false, 1);
    book.note_ack("g", "m1", &package_tag(&pkg), KpOutcome::Commit);
    book.note_ack("g", "m1", &package_tag(&pkg), KpOutcome::Cannot);
    assert!(!book.walk_step_due("g"), "a later Cannot took back the device's seat claim: the walk stepped past it");
    assert!(book.walk_package("g").is_none(), "a later Cannot took back the claim: the package would be sent again");
}

/// F7 where no roster names the claim: a leaf whose device is another identity's bare
/// master id (whoever holds that master key can sign one), certified by a member whose
/// roster we do not hold, is refused like the bare master itself.
#[test]
fn a_bare_master_id_under_another_members_cert_founds_nothing() {
    let _lock = super::resolver::test_lock();
    super::resolver::clear_all();
    let sid = sid("b2e9");
    let (o_dev, o_master) = (kp(221), kp(222));
    let (od, om) = (o_dev.peer_id(), o_master.peer_id());
    let (xm, xd, nm, nd) = (kp(223).peer_id(), kp(224).peer_id(), kp(225).peer_id(), kp(226).peer_id());
    super::resolver::update_many(&om, [od.as_str()]);
    super::resolver::update_many(&xm, [xd.as_str()]);
    super::resolver::note_roster(&xm);
    // No roster of N and no device linked to it yet: N's cert alone speaks for its leaves.
    let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
    member(&mut state, &om, None);
    member(&mut state, &nm, None);
    let mls = MlsManager::new(&o_dev, &o_master).unwrap();
    mls.lead.list_room(&sid, true);
    let online = rooms(&sid, &[&od, &nd, &xm]);
    let judge = |device: &str| {
        let leaf = LeafIdentity { device: device.to_string(), master: nm.clone() };
        founding_on_key_package(&mls, &state, &sid, None, &leaf, false, &om, &online)
    };
    let unrostered = !super::resolver::holds_roster_of(&nm) && super::resolver::is_bare_master(&xm);
    let posing = judge(&xm);
    let counted = judge(&nd);
    super::resolver::clear_all();
    assert!(unrostered, "precondition: we judge nothing of N's devices, and X's id is a bare master");
    assert_eq!(posing, FoundOn::NotHere, "a bare master id under another member's cert was judged for the founding");
    assert_ne!(counted, FoundOn::NotHere, "precondition: a counted device of the member is judged");
}
