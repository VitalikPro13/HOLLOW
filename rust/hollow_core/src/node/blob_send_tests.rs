use super::*;

#[test]
fn s5_sends_allowed_is_false_before_the_relay_answers() {
    let d = "12D3KooWs5FloorUnknown";
    assert!(!sends_allowed(d), "no session yet: v2/v3");
    note_relay_floor(d, Some(V4_FLOOR));
    assert!(sends_allowed(d));
    forget_relay_floor(d);
    assert!(!sends_allowed(d), "the session ended: unknown again");
}

/// No relay session, or our node not answering at all, is no refusal: a large send waits. What
/// a relay or our node that did answer says stands.
#[test]
fn e16s9_only_a_silence_is_waited_for() {
    use crate::node::node_offer::{tests as off, Ingested, OwnBody};
    let _g = off::guard();
    let w = off::world(off::Ident::new(10, 1), &[]);
    let (me, d, t) = (w.me.master(), "12D3KooWe16s9Silence", off::now());
    let waits = |own: OwnWhy| unanswered(&w.store, &me, d, &Err(own));
    assert!(waits(OwnWhy::NoFloor) && !relay_answered(d), "no session");
    note_relay_floor(d, None);
    assert!(!waits(OwnWhy::NoFloor) && relay_answered(d), "a relay that tells no floor said so");
    note_relay_floor(d, Some(14));
    assert!(!waits(OwnWhy::NoFloor), "nor one that lets 0.14 in");
    forget_relay_floor(d);
    assert!(waits(OwnWhy::NoFloor), "the session ended");

    assert!(!waits(OwnWhy::NodeDown), "no node of ours is not a silent one");
    let a = off::addr(1);
    let own = crate::node::node_offer::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: a.endpoint.clone(), key: a.key.clone(), removed: false }, t);
    assert!(matches!(crate::node::node_offer::ingest_own(&w.store, &me, &w.me.dev(0), &own, t), Ingested::Stored { .. }));
    assert!(waits(OwnWhy::NodeDown), "it does not answer");
    let target = crate::node::hbp_client::NodeTarget { addr: a, own: true };
    crate::node::hbp_client::mark_key_changed_for_test(&target);
    let changed = waits(OwnWhy::NodeDown);
    crate::node::hbp_client::forget_key_changed(&target);
    assert!(!changed, "another node answers there");
    for own in [OwnWhy::NoNode, OwnWhy::NodeFull, OwnWhy::OverLimit(1), OwnWhy::TooBig, OwnWhy::NoSpace, OwnWhy::TooBigToClean] {
        assert!(!waits(own.clone()), "{own:?} is a refusal");
    }
    assert!(!unanswered(&w.store, &me, d, &Ok(Lane::Large)));
}

#[test]
fn s5_sends_stay_v2_on_a_relay_that_admits_old_clients() {
    let d = "12D3KooWs5FloorAdmit";
    note_relay_floor(d, Some(14));
    assert!(!sends_allowed(d), "a relay that lets 0.14 in");
    note_relay_floor(d, Some(16));
    assert!(sends_allowed(d));
    assert!(!sends_allowed("12D3KooWs5FloorOther"), "per device: another node's relay says nothing here");
    note_relay_floor(d, None);
}

#[test]
fn s5_wants_blob_needs_the_floor_a_dm_a_whole_file_and_our_node() {
    let d = "12D3KooWs5Wants";
    let store = crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
    note_relay_floor(d, Some(V4_FLOOR));
    // No node configured: never, whatever else holds.
    assert!(wants_blob(&store, "12D3KooWs5Master", d, true, 10).is_none());
    note_relay_floor(d, None);
}

struct Counting(Arc<Mutex<Vec<String>>>);

impl BlobPlacer for Counting {
    fn place(&self, job: PlaceJob) -> PlaceFuture {
        self.0.lock().unwrap().push(format!("{}:{}", job.device, job.fid));
        Box::pin(async {})
    }
}

#[tokio::test]
async fn s5_placers_are_per_device() {
    let (a, b) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    set_placer("dev-a", Some(Arc::new(Counting(a.clone()))));
    set_placer("dev-b", Some(Arc::new(Counting(b.clone()))));
    let job = |device: &str, fid: &str| {
        let (_, sealed) = seal_for_send(b"x", true);
        let s = sealed.unwrap().sealed;
        PlaceJob {
            fid: fid.into(), node: NodeAddr { key: "11".repeat(32), endpoint: "https://n".into() }, id: s.id,
            index: s.index, key: s.key, prefix: s.prefix, size: 1, source: "/x".into(), local_master: "m".into(),
            device: device.into(), db_path: "p".into(), db_passphrase: "q".into(),
        }
    };
    enqueue(job("dev-a", "f1"));
    enqueue(job("dev-b", "f2"));
    enqueue(job("dev-c", "f3"));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(*a.lock().unwrap(), vec!["dev-a:f1"]);
    assert_eq!(*b.lock().unwrap(), vec!["dev-b:f2"]);
    set_placer("dev-a", None);
    set_placer("dev-b", None);
}

/// Review S5 8e: the push fetch logs in as the same device as the main node, so only the main
/// node's session may write the relay floor.
#[test]
fn s5_only_the_main_nodes_session_writes_the_relay_floor() {
    let read = |rel: &str| {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node").join(rel))
            .unwrap()
            .replace("\r\n", "\n")
    };
    assert!(!read("fetch.rs").contains("_relay_floor"), "the push fetch writes no relay floor");
    let ws = read("ws_client.rs");
    let login = &ws[ws.find("async fn connect_and_auth(").expect("the shared login")..];
    let login = &login[..login.find("\n}\n").expect("its end")];
    assert!(!login.contains("_relay_floor"), "the login the push fetch shares writes no relay floor");
}

// -- S7: the route (D7) --

const MIB: u64 = 1 << 20;

fn status() -> StatusFacts {
    StatusFacts { accepting: true, quota_bytes: 1 << 40, max_file_bytes: None, byte_caps: vec![] }
}

fn facts(size: u64) -> RouteFacts {
    RouteFacts {
        dm: true,
        saved: false,
        size,
        floor: true,
        node: Some(NodeFacts { public: true, status: Some(status()) }),
        free_disk: Some(1 << 40),
        friend: Some(FriendFacts { live_offer: true, answer: Answer::Accepted, blocked: false }),
        too_big_to_clean: false,
    }
}

#[test]
fn s7_the_route_table() {
    let big = 40 * MIB;
    let small = 2 * MIB;
    let r = |f: RouteFacts| send_route(&f);
    let with = |size: u64, edit: &dyn Fn(&mut RouteFacts)| {
        let mut f = facts(size);
        edit(&mut f);
        r(f)
    };
    // Accepted friend, public node, live offer.
    assert_eq!(r(facts(small)), Route { own: Ok(Lane::Small), friend: FriendPath::Node });
    assert_eq!(r(facts(big)), Route { own: Ok(Lane::Large), friend: FriendPath::Node });
    // Unanswered: the node (W2 lands a placeholder on 0.15). Declined: never.
    let unanswered = with(big, &|f| f.friend.as_mut().unwrap().answer = Answer::Unanswered);
    assert_eq!(unanswered.friend, FriendPath::Node);
    let declined = with(big, &|f| f.friend.as_mut().unwrap().answer = Answer::Declined);
    assert_eq!(declined, Route { own: Ok(Lane::Large), friend: FriendPath::Refused(RefuseWhy::Declined) }, "not sent at all (decision 1)");
    assert_eq!(with(small, &|f| f.friend.as_mut().unwrap().answer = Answer::Declined).friend, FriendPath::Direct);
    // No live offer for the current node, or a withdraw held: refused, never node-only.
    let no_offer = with(big, &|f| f.friend.as_mut().unwrap().live_offer = false);
    assert_eq!(no_offer, Route { own: Ok(Lane::Large), friend: FriendPath::Refused(RefuseWhy::NotOffered) });
    // Blocked: they see nothing, so it reads as never offered.
    assert_eq!(with(big, &|f| f.friend.as_mut().unwrap().blocked = true).friend, FriendPath::Refused(RefuseWhy::NotOffered));
    let declined_blocked = with(big, &|f| {
        let fr = f.friend.as_mut().unwrap();
        fr.answer = Answer::Declined;
        fr.blocked = true;
    });
    assert_eq!(declined_blocked.friend, FriendPath::Refused(RefuseWhy::NotOffered), "a blocked decliner is not named");
    // Saved messages: siblings only, always "own".
    let saved = with(big, &|f| {
        f.saved = true;
        f.friend = None;
    });
    assert_eq!(saved, Route { own: Ok(Lane::Large), friend: FriendPath::Node });
    // A channel post never.
    assert_eq!(with(big, &|f| f.dm = false).own, Err(OwnWhy::NotDm));
    // No floor: today's paths, and nothing over the cap (fail closed).
    let no_floor = with(big, &|f| f.floor = false);
    assert_eq!(no_floor, Route { own: Err(OwnWhy::NoFloor), friend: FriendPath::Refused(RefuseWhy::NoNode) });
    assert_eq!(with(small, &|f| f.floor = false), Route { own: Err(OwnWhy::NoFloor), friend: FriendPath::Direct });
    // No node, node down, node full.
    assert_eq!(with(big, &|f| f.node = None).friend, FriendPath::Refused(RefuseWhy::NoNode));
    assert_eq!(with(big, &|f| f.node.as_mut().unwrap().status = None).friend, FriendPath::Refused(RefuseWhy::NodeDown));
    assert_eq!(with(big, &|f| f.node.as_mut().unwrap().status.as_mut().unwrap().accepting = false).friend, FriendPath::Refused(RefuseWhy::NodeFull));
    // No disk for the large copy.
    assert_eq!(with(big, &|f| f.free_disk = Some(big)).own, Err(OwnWhy::NoSpace));
    assert_eq!(with(big, &|f| f.free_disk = Some(big)).friend, FriendPath::Refused(RefuseWhy::NoSpace));
    let saved_no_space = with(big, &|f| {
        f.saved = true;
        f.friend = None;
        f.free_disk = Some(big);
    });
    assert_eq!(saved_no_space.friend, FriendPath::Refused(RefuseWhy::NoSpace), "Saved messages refuse too");
    // Past the blob cap.
    assert_eq!(with(crate::node::blob::MAX_SIZE + 1, &|_| {}).own, Err(OwnWhy::TooBig));
    assert_eq!(with(0, &|_| {}).own, Err(OwnWhy::Empty));
}

/// M1: a photo, raw or sound file past the in-memory clean is refused with its own reason
/// wherever our node would carry it, ahead of the node's state; under the direct cap, or
/// with no node at all, nothing changes.
#[test]
fn s7_m1_a_file_too_big_to_clean_is_refused_with_its_own_reason() {
    let refused = Route { own: Err(OwnWhy::TooBigToClean), friend: FriendPath::Refused(RefuseWhy::TooBigToClean) };
    assert_eq!(RefuseWhy::TooBigToClean.as_str(), "too_big_to_clean");
    let big = 300 * MIB;
    assert_eq!(send_route(&facts(big)).friend, FriendPath::Node, "premise: the node carries it");
    let mut f = facts(big);
    f.too_big_to_clean = true;
    assert_eq!(send_route(&f), refused);
    f.saved = true;
    f.friend = None;
    assert_eq!(send_route(&f), refused, "Saved messages too");
    let mut down = facts(big);
    down.too_big_to_clean = true;
    down.node.as_mut().unwrap().status = None;
    assert_eq!(send_route(&down), refused, "the bound outranks a node that is down");
    let mut no_node = facts(big);
    no_node.too_big_to_clean = true;
    no_node.node = None;
    assert_eq!(send_route(&no_node).friend, FriendPath::Refused(RefuseWhy::NoNode), "no node: the 34 MB line");
    let mut small = facts(MIB);
    small.too_big_to_clean = true;
    assert_eq!(send_route(&small), Route { own: Ok(Lane::Small), friend: FriendPath::Node }, "under the cap the bound never applies");
}

#[test]
fn s7_a_home_only_node_refuses_large_dm_files() {
    let mut f = facts(40 * MIB);
    f.node.as_mut().unwrap().public = false;
    let r = send_route(&f);
    assert_eq!(r.own, Ok(Lane::Large), "our own node would take it");
    assert_eq!(r.friend, FriendPath::Refused(RefuseWhy::HomeOnly), "a node only our network reaches serves no friend");
    f.friend.as_mut().unwrap().answer = Answer::Declined;
    assert_eq!(send_route(&f).friend, FriendPath::Refused(RefuseWhy::HomeOnly), "home only, whatever they answered");
    f.size = MIB;
    assert_eq!(send_route(&f).friend, FriendPath::Direct, "under the direct cap: bytes as today, no ref");
}

#[test]
fn s7_no_live_offer_for_the_current_node_refuses_large_dm_files() {
    let mut f = facts(40 * MIB);
    f.friend.as_mut().unwrap().live_offer = false;
    for answer in [Answer::Accepted, Answer::Unanswered, Answer::Declined] {
        f.friend.as_mut().unwrap().answer = answer;
        assert_eq!(send_route(&f).friend, FriendPath::Refused(RefuseWhy::NotOffered), "{answer:?}");
    }
}

#[test]
fn s7_the_route_compares_the_padded_size() {
    let size = 40 * MIB + 1;
    let padded = crate::node::blob::padded_len(size);
    assert!(padded > size);
    let mut f = facts(size);
    f.node.as_mut().unwrap().status.as_mut().unwrap().max_file_bytes = Some(size);
    assert_eq!(send_route(&f).own, Err(OwnWhy::OverLimit(size)), "the node judges the padded size");
    f.node.as_mut().unwrap().status.as_mut().unwrap().max_file_bytes = Some(padded);
    assert_eq!(send_route(&f).own, Ok(Lane::Large));
}

#[test]
fn s7_the_route_compares_what_the_node_reserves() {
    let size = 40 * MIB;
    let reserve = reservation(size).unwrap();
    let g = crate::node::blob::Geometry::for_size(size).unwrap();
    assert_eq!(reserve, g.cipher_len() + g.index_len() as u64 + 64);
    for cap in [reserve - 1, crate::node::blob::padded_len(size)] {
        let mut f = facts(size);
        f.node.as_mut().unwrap().status.as_mut().unwrap().byte_caps = vec![1 << 40, cap];
        assert_eq!(send_route(&f).own, Err(OwnWhy::TooBig), "a day's byte budget of {cap}");
        let mut f = facts(size);
        f.node.as_mut().unwrap().status.as_mut().unwrap().quota_bytes = cap;
        assert_eq!(send_route(&f).own, Err(OwnWhy::TooBig), "a quota of {cap}");
    }
    let mut f = facts(size);
    f.node.as_mut().unwrap().status.as_mut().unwrap().byte_caps = vec![reserve];
    assert_eq!(send_route(&f).own, Ok(Lane::Large), "exactly the reservation fits");
}

#[test]
fn s7_ref_targets_and_the_route_agree() {
    use crate::node::node_offer::tests::{self as off, Ident};
    use crate::node::node_offer::{self as no, OwnBody};
    let _g = off::guard();
    let friend = Ident::new(10, 1);
    let w = off::world(Ident::new(30, 2), &[&friend]);
    let (me, fm) = (w.me.master(), friend.master());
    let node = off::addr(1);
    let own = no::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false }, off::now());
    assert!(matches!(no::ingest_own(&w.store, &me, &w.me.dev(0), &own, off::now()), no::Ingested::Stored { .. }));
    crate::node::resolver::update(&friend.dev(0), &fm);
    crate::node::resolver::update(&w.me.dev(1), &me);
    let targets = vec![friend.dev(0), w.me.dev(1)];
    let route_says_node = |w: &off::World| friend_takes_node(&friend_facts(&w.store, &me, &fm), true);

    // Granted, but no offer held for them yet: no ref, and the route says no node.
    let grants = no::sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None }, off::now() + 1);
    assert!(matches!(no::ingest_own(&w.store, &me, &w.me.dev(0), &grants, off::now()), no::Ingested::Stored { .. }));
    let got = ref_targets(&w.store, &me, &fm, &targets);
    assert!(!route_says_node(&w) && !got.contains(&friend.dev(0)), "a grant alone is no offer");
    assert!(got.contains(&w.me.dev(1)), "our own sibling always gets the ref");

    // A live offer for the current node: both say yes.
    let offer = no::sign_offer(&w.me.d[0], &me, &fm, off::now(), Some(node.clone()));
    no::record_sent_offer(&w.store, &offer);
    assert!(route_says_node(&w));
    assert!(ref_targets(&w.store, &me, &fm, &targets).contains(&friend.dev(0)));

    // Their decline: both say no.
    let decline = no::sign_choice(&friend.d[0], &fm, &me, &offer, false, off::now() + 2);
    assert!(!matches!(no::ingest_choice(&w.store, &me, &friend.dev(0), &decline, off::now()), no::Ingested::Refused(_)));
    assert!(!route_says_node(&w));
    assert!(!ref_targets(&w.store, &me, &fm, &targets).contains(&friend.dev(0)));
}

#[test]
fn s7_before_w2_an_unanswered_friend_gets_no_node_only_file() {
    set_pre_w2_for_test(true);
    let f = |a| FriendFacts { live_offer: true, answer: answer_for_build(a), blocked: false };
    assert!(!friend_takes_node(&f(Answer::Unanswered), true), "a 0.15 friend could drop the header");
    assert!(friend_takes_node(&f(Answer::Accepted), true));
    set_pre_w2_for_test(false);
    assert!(friend_takes_node(&f(Answer::Unanswered), true), "with W2 in the base, the node");
}

/// F11 (U23): a node-only post's card learns that its friend declined our node after the
/// send; an accept or no answer is not a decline, nor is Saved messages.
#[test]
fn s7_a_declined_friend_marks_our_node_only_post() {
    use crate::node::node_offer::tests::{self as off, Ident};
    use crate::node::node_offer::{self as no, OwnBody};
    let _g = off::guard();
    let friend = Ident::new(11, 1);
    let w = off::world(Ident::new(32, 1), &[&friend]);
    let (me, fm) = (w.me.master(), friend.master());
    let node = off::addr(1);
    let own = no::sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false }, off::now());
    assert!(matches!(no::ingest_own(&w.store, &me, &w.me.dev(0), &own, off::now()), no::Ingested::Stored { .. }));
    let grants = no::sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None }, off::now() + 1);
    assert!(matches!(no::ingest_own(&w.store, &me, &w.me.dev(0), &grants, off::now()), no::Ingested::Stored { .. }));
    let (fid, saved) = ("a".repeat(64), "b".repeat(64));
    let card = |fid: &str, ctx: &str| {
        w.store.insert_file_metadata(fid, "a.bin", "bin", "x", 50 << 20, 0, false, None, None, Some("m1"), "dm", ctx, &me, true, 1, None, None, None).unwrap();
    };
    card(&fid, &fm);
    card(&saved, &me);
    let offer = no::sign_offer(&w.me.d[0], &me, &fm, off::now() + 2, Some(node.clone()));
    no::record_sent_offer(&w.store, &offer);
    assert_eq!(friend_answer_of(&w.store, &me, &fid), Some(Answer::Unanswered), "no answer yet");
    let yes = no::sign_choice(&friend.d[0], &fm, &me, &offer, true, off::now() + 3);
    assert!(!matches!(no::ingest_choice(&w.store, &me, &friend.dev(0), &yes, off::now()), no::Ingested::Refused(_)));
    assert_eq!(friend_answer_of(&w.store, &me, &fid), Some(Answer::Accepted), "accepted");
    let nope = no::sign_choice(&friend.d[0], &fm, &me, &offer, false, off::now() + 4);
    assert!(!matches!(no::ingest_choice(&w.store, &me, &friend.dev(0), &nope, off::now()), no::Ingested::Refused(_)));
    assert_eq!(friend_answer_of(&w.store, &me, &fid), Some(Answer::Declined), "declined after the send");
    assert_eq!(friend_answer_of(&w.store, &me, &saved), None, "Saved messages has no friend");
}
