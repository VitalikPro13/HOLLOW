//! Gates of storage node offers, choices and own settings (design V2 B9), store-level.

use super::*;
use crate::identity::roster::{self, Roster};

const DAY: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn kp(tag: u8) -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[tag; 32])
}

pub(crate) fn guard() -> std::sync::MutexGuard<'static, ()> {
    let g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    crate::node::blocklist::clear_for_test();
    g
}

/// One identity: master, recovery key and devices, the first device founding it.
pub(crate) struct Ident {
    pub m: NativeKeypair,
    pub r: NativeKeypair,
    pub d: Vec<NativeKeypair>,
    /// Genesis time: fixed, so every roster built for this identity shares one base.
    pub at: i64,
}

impl Ident {
    pub(crate) fn new(base: u8, devices: usize) -> Self {
        Ident { m: kp(base), r: kp(base + 1), d: (0..devices).map(|i| kp(base + 2 + i as u8)).collect(), at: now() - 60_000 }
    }
    pub(crate) fn master(&self) -> String {
        self.m.peer_id()
    }
    pub(crate) fn dev(&self, i: usize) -> String {
        self.d[i].peer_id()
    }
    /// The first device founds the identity and vouches every other.
    pub(crate) fn roster(&self) -> Roster {
        let mut r = Roster::genesis(&self.m, &self.r, &self.d[0], self.at);
        let base = r.base();
        for d in &self.d[1..] {
            r.add_consent(roster::sign_consent(d, &self.master()));
            r.add_vouch(roster::sign_vouch(&self.d[0], &self.master(), &base, &d.peer_id()));
        }
        r
    }
    pub(crate) fn remove(&self, r: &mut Roster, by: usize, who: usize) {
        let base = r.base();
        r.add_removal(roster::sign_removal(&self.d[by], &self.master(), &base, &self.dev(who), &[]));
    }
}

pub(crate) fn now() -> i64 {
    crate::node::frame_auth::now_ms()
}

pub(crate) struct World {
    pub _tmp: crate::test_tmp::TestDir,
    pub store: MessageStore,
    pub me: Ident,
}

/// `me`'s device 0 store, holding `me`'s roster and each other identity's, each an
/// accepted friend.
pub(crate) fn world(me: Ident, others: &[&Ident]) -> World {
    let tmp = crate::test_tmp::tempdir().unwrap();
    let path = tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let store = MessageStore::open(&path, &"ab".repeat(32)).unwrap();
    crate::node::roster_book::merge_for_test(&store, &me.roster(), &me.master(), &me.dev(0));
    for o in others {
        crate::node::roster_book::merge_for_test(&store, &o.roster(), &me.master(), &me.dev(0));
        store.save_friend(&o.master(), "accepted", "outgoing", now() - DAY).unwrap();
    }
    World { _tmp: tmp, store, me }
}

pub(crate) fn addr(n: u8) -> NodeAddr {
    NodeAddr { key: hex::encode([n; 32]), endpoint: format!("https://node{n}.example.com/") }
}

fn nid(n: u8) -> String {
    node_id(&[n; 32])
}

#[test]
fn s3_an_offer_from_a_counted_owner_device_lands_and_counts_once_accepted() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let w = world(Ident::new(30, 2), &[&owner]);
    let t = now();
    let offer = sign_offer(&owner.d[1], &owner.master(), &w.me.master(), t, Some(addr(1)));
    assert_eq!(ingest_offer(&w.store, &w.me.master(), &owner.dev(1), &offer, t), Ingested::Stored { answer_due: true });
    assert_eq!(usable(&w.store, &w.me.master(), &owner.master(), &nid(1)), None, "nothing is fetched before an accept");
    let choice = sign_choice(&w.me.d[0], &w.me.master(), &owner.master(), &offer, true, t + 1);
    record_own_choice(&w.store, &choice);
    assert_eq!(usable(&w.store, &w.me.master(), &owner.master(), &nid(1)), Some(addr(1)));
    assert_eq!(unanswered(&w.store), Vec::new());
}

#[test]
fn s3_an_offer_addressed_to_another_friend_is_refused() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let other = Ident::new(50, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let offer = sign_offer(&owner.d[0], &owner.master(), &other.master(), now(), Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &offer, now()), Ingested::Refused(_)));
    assert!(w.store.node_in_get(&owner.master()).is_none());
}

#[test]
fn s3_an_offer_from_a_stranger_is_refused() {
    let _g = guard();
    let stranger = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[]);
    crate::node::roster_book::merge_for_test(&w.store, &stranger.roster(), &w.me.master(), &w.me.dev(0));
    let offer = sign_offer(&stranger.d[0], &stranger.master(), &w.me.master(), now(), Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &stranger.dev(0), &offer, now()), Ingested::Refused(_)));
    assert!(w.store.node_in_get(&stranger.master()).is_none());
}

#[test]
fn s3_a_blocked_owners_offer_never_reaches_the_store() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    crate::node::blocklist::block(&owner.master());
    let offer = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), now(), Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &offer, now()), Ingested::Refused(_)));
    assert!(w.store.node_in_get(&owner.master()).is_none());
    crate::node::blocklist::clear_for_test();
}

#[test]
fn s3_an_offer_from_the_bare_master_is_refused() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let offer = sign_offer(&owner.m, &owner.master(), &w.me.master(), now(), Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.master(), &offer, now()), Ingested::Refused(_)));
}

/// F2: someone with only a backup signs a pending join nobody refuses; after seven days
/// the fold counts it at contacts, but authority() never does, so its offer is nothing.
#[test]
fn s3_an_offer_from_a_matured_pending_device_is_refused() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let p = kp(19);
    let mut r = owner.roster();
    r.add_consent(roster::sign_consent(&p, &owner.master()));
    r.add_pending(roster::sign_pending(&owner.m, &r.base(), &p.peer_id()));
    let t = now();
    assert!(r.verified(t).fold(|_| Some(t - 8 * DAY), t).is_member(&p.peer_id()), "control: the fold counts it");
    assert!(!r.verified(t).authority().counts(&p.peer_id()));
    let w = world(Ident::new(30, 1), &[&owner]);
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    w.store.set_roster_seen(&owner.master(), &r.base(), &p.peer_id(), t - 8 * DAY).unwrap();
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&p.peer_id()), owner.master(), "control: our fold places it");
    let honest = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &honest, t), Ingested::Stored { .. }));
    let thief = sign_offer(&p, &owner.master(), &w.me.master(), t + 10, Some(addr(9)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &p.peer_id(), &thief, t + 10), Ingested::Refused(_)));
    assert_eq!(w.store.node_in_get(&owner.master()).and_then(|r| r.offer()), Some(honest));
}

#[test]
fn s3_an_offer_from_a_removed_device_is_refused() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let w = world(Ident::new(30, 1), &[&owner]);
    let mut r = owner.roster();
    owner.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    let offer = sign_offer(&owner.d[1], &owner.master(), &w.me.master(), now(), Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(1), &offer, now()), Ingested::Refused(_)));
}

/// F8: a removed device's offer, stamped ahead, never keeps a counted device's re-sign out.
#[test]
fn s3_a_resign_replaces_a_removed_devices_newer_offer() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    let thief = sign_offer(&owner.d[1], &owner.master(), &w.me.master(), t + 200_000, Some(addr(9)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(1), &thief, t + 200_000), Ingested::Stored { .. }));
    let mut r = owner.roster();
    owner.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    assert_eq!(usable(&w.store, &w.me.master(), &owner.master(), &nid(9)), None, "an uncounted signer's offer is unusable");
    let resign = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &resign, t), Ingested::Stored { .. }));
}

#[test]
fn s3_a_late_older_offer_never_undoes_a_withdraw() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    let o = &owner.d[0];
    let (m, me) = (owner.master(), w.me.master());
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(0), &sign_offer(o, &m, &me, t, Some(addr(1))), t + 100), Ingested::Stored { .. }));
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(0), &sign_offer(o, &m, &me, t + 100, None), t + 100), Ingested::Stored { .. }));
    let late = sign_offer(o, &m, &me, t + 50, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(0), &late, t + 100), Ingested::Held { .. }));
    assert_eq!(w.store.node_in_get(&m).and_then(|r| r.offer()).and_then(|o| o.node), None);
}

#[test]
fn s3_an_offer_stamped_past_its_frame_is_refused() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    let ahead = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t + crate::node::frame_auth::LIVE_SKEW_MS + 1, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &ahead, t), Ingested::Refused(_)));
}

/// F5: judged against when the earlier friendship ENDED, with the skew's slack.
#[test]
fn s3_an_offer_from_an_earlier_friendship_is_refused_but_one_right_after_a_readd_lands() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    crate::node::social::note_removal(&w.store, &owner.master(), t - 1000);
    let old = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t - 1000 - crate::node::frame_auth::LIVE_SKEW_MS - 1, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &old, t), Ingested::Refused(_)));
    let skewed = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t - 1000 - 60_000, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &skewed, t), Ingested::Stored { .. }));
}

/// F1: an offer we already hold brings back our current answer to it.
#[test]
fn s3_a_repeated_offer_brings_back_the_current_choice() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    let offer = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t, Some(addr(1)));
    ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &offer, t);
    let choice = sign_choice(&w.me.d[0], &w.me.master(), &owner.master(), &offer, true, t + 1);
    record_own_choice(&w.store, &choice);
    assert_eq!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &offer, t), Ingested::Held { reanswer: Some(choice) });
}

#[test]
fn s3_a_new_endpoint_needs_a_new_accept() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    let first = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t, Some(addr(1)));
    ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &first, t);
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &w.me.master(), &owner.master(), &first, true, t + 1));
    let moved = NodeAddr { key: addr(1).key, endpoint: "https://elsewhere.example.com/".into() };
    let again = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t + 2, Some(moved));
    assert_eq!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &again, t + 2), Ingested::Stored { answer_due: true });
    assert_eq!(usable(&w.store, &w.me.master(), &owner.master(), &nid(1)), None, "the old accept covers the old address only");
}

/// N9: a withdraw ends consent; the same address offered again asks again.
#[test]
fn s3_a_reoffer_after_a_withdraw_asks() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let first = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(0), &first, t);
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &first, true, t + 1));
    ingest_offer(&w.store, &me, &owner.dev(0), &sign_offer(&owner.d[0], &m, &me, t + 2, None), t + 2);
    let back = sign_offer(&owner.d[0], &m, &me, t + 3, Some(addr(1)));
    assert_eq!(ingest_offer(&w.store, &me, &owner.dev(0), &back, t + 3), Ingested::Stored { answer_due: true });
    assert_eq!(usable(&w.store, &me, &m, &nid(1)), None);
}

/// F10, and an answer to an earlier offer.
#[test]
fn s3_a_choice_for_an_unknown_node_alerts_the_owner() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 1), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let old = sign_offer(&w.me.d[0], &me, &f, t, Some(addr(1)));
    record_sent_offer(&w.store, &old);
    let now_offer = sign_offer(&w.me.d[0], &me, &f, t + 1, Some(addr(2)));
    record_sent_offer(&w.store, &now_offer);
    let never = sign_offer(&w.me.d[0], &me, &f, t, Some(addr(9)));
    let foreign = sign_choice(&friend.d[0], &f, &me, &never, true, t + 2);
    assert_eq!(ingest_choice(&w.store, &me, &friend.dev(0), &foreign, t + 2), Ingested::Foreign);
    let late = sign_choice(&friend.d[0], &f, &me, &old, true, t + 2);
    assert!(matches!(ingest_choice(&w.store, &me, &friend.dev(0), &late, t + 2), Ingested::Refused(_)));
    let current = sign_choice(&friend.d[0], &f, &me, &now_offer, true, t + 2);
    assert_eq!(ingest_choice(&w.store, &me, &friend.dev(0), &current, t + 2), Ingested::Stored { answer_due: false });
    assert_eq!(w.store.node_out_get(&f).and_then(|r| r.choice()), Some(current));
}

/// F8: a decline made on this device wins here over a sibling's accept.
#[test]
fn s3_a_removed_siblings_accept_never_overrides_a_decline() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 2), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let offer = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(0), &offer, t);
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &offer, false, t + 1));
    let sibling = sign_choice(&w.me.d[1], &me, &m, &offer, true, t + 2);
    assert_eq!(ingest_choice(&w.store, &me, &w.me.dev(1), &sibling, t + 2), Ingested::Stored { answer_due: false });
    assert_eq!(usable(&w.store, &me, &m, &nid(1)), None, "our own decline holds on this device");
}

/// F4: a removed sibling's node setting falls back to the one a counted device made.
#[test]
fn s3_a_removed_siblings_node_change_is_undone() {
    let _g = guard();
    let w = world(Ident::new(10, 2), &[]);
    let me = w.me.master();
    let t = now();
    let honest = sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr(1).endpoint, key: addr(1).key, removed: false }, t);
    let evil = sign_own(&w.me.d[1], &me, OwnBody::Node { endpoint: addr(9).endpoint, key: addr(9).key, removed: false }, t + 10);
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &honest, t), Ingested::Stored { .. }));
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(1), &evil, t + 10), Ingested::Stored { .. }));
    assert_eq!(own_node(&w.store, &me), Some(addr(9)));
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert_eq!(own_node(&w.store, &me), Some(addr(1)));
}

#[test]
fn s3_an_own_setting_from_an_uncounted_signer_is_refused() {
    let _g = guard();
    let w = world(Ident::new(10, 1), &[]);
    let me = w.me.master();
    let stranger = kp(99);
    let s = sign_own(&stranger, &me, OwnBody::Default { value: "always".into() }, now());
    assert!(matches!(ingest_own(&w.store, &me, &stranger.peer_id(), &s, now()), Ingested::Refused(_)));
    let bare = sign_own(&w.me.m, &me, OwnBody::Default { value: "always".into() }, now());
    assert!(matches!(ingest_own(&w.store, &me, &me, &bare, now()), Ingested::Refused(_)));
    assert_eq!(offer_default(&w.store, &me), "ask");
}

/// N5: a file is fetched only from its own author's node.
#[test]
fn s3_a_file_uses_only_its_authors_node() {
    let _g = guard();
    let a = Ident::new(10, 1);
    let b = Ident::new(50, 1);
    let w = world(Ident::new(30, 1), &[&a, &b]);
    let (t, me) = (now(), w.me.master());
    for (o, n) in [(&a, 1u8), (&b, 2u8)] {
        let offer = sign_offer(&o.d[0], &o.master(), &me, t, Some(addr(n)));
        ingest_offer(&w.store, &me, &o.dev(0), &offer, t);
        record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &o.master(), &offer, true, t + 1));
    }
    assert_eq!(usable(&w.store, &me, &a.master(), &nid(1)), Some(addr(1)));
    assert_eq!(usable(&w.store, &me, &a.master(), &nid(2)), None, "B's node never serves A's file");
}

#[test]
fn s3_grants_reach_only_picked_accepted_friends_and_withdraw_on_removal() {
    let _g = guard();
    let b = Ident::new(30, 1);
    let c = Ident::new(50, 1);
    let w = world(Ident::new(10, 1), &[&b, &c]);
    let (t, me) = (now(), w.me.master());
    assert!(offers_due(&w.store, &me).is_empty(), "no node, no offer");
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr(1).endpoint, key: addr(1).key, removed: false }, t), t);
    assert!(offers_due(&w.store, &me).is_empty(), "a node alone offers nobody");
    let picks = { let mut p = vec![b.master()]; p.sort(); p };
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "picked".into(), picks, left_out: None }, t + 1), t + 1);
    let due = offers_due(&w.store, &me);
    assert_eq!(due.iter().map(|d| d.0.clone()).collect::<Vec<_>>(), vec![b.master()]);
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &b.master(), t + 2, Some(addr(1))));
    assert!(offers_due(&w.store, &me).is_empty());
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "none".into(), picks: vec![], left_out: None }, t + 3), t + 3);
    assert_eq!(offers_due(&w.store, &me), vec![(b.master(), None, t + 2)], "the grant's removal withdraws");
}

#[test]
fn s3_a_full_node_book_pages_and_every_page_fits() {
    let _g = guard();
    let w = world(Ident::new(10, 1), &[]);
    let me = w.me.master();
    let t = now();
    for i in 0..400u32 {
        let f = kp(100 + (i % 100) as u8).peer_id() + &i.to_string();
        let s = NodeOfferStmt { v: 1, owner: me.clone(), friend: f.clone(), at: t, node: Some(addr(1)), by: w.me.dev(0), sig: "x".repeat(88) };
        w.store.node_out_put_offer(&f, &serde_json::to_string(&s).unwrap(), t, &w.me.dev(0), "a").unwrap();
    }
    let pages = book_pages(&w.store);
    assert!(pages.len() > 1);
    let total: usize = pages.iter().map(|p| p.offers.len()).sum();
    assert_eq!(total, 400);
    for p in &pages {
        assert!(serde_json::to_vec(p).unwrap().len() <= MAX_BOOK_BYTES);
    }
}

#[test]
fn s3_health_from_a_non_friend_is_ignored() {
    let _g = guard();
    let stranger = Ident::new(50, 1);
    let w = world(Ident::new(30, 1), &[]);
    crate::node::roster_book::merge_for_test(&w.store, &stranger.roster(), &w.me.master(), &w.me.dev(0));
    let note = note(1, "owner", true);
    assert_eq!(take_health(&w.store, &w.me.master(), &stranger.dev(0), &note, now()), None);
}

fn changed_offer(o: &NodeOfferStmt) -> NodeOfferStmt {
    NodeOfferStmt { at: o.at + 1, ..o.clone() }
}

#[test]
fn s3_statements_bind_every_field() {
    let a = kp(1);
    let base = sign_offer(&a, &kp(2).peer_id(), &kp(3).peer_id(), 5, Some(addr(1)));
    let mut changed = vec![base.clone(), base.clone(), base.clone(), base.clone(), base.clone()];
    changed[0].owner = kp(4).peer_id();
    changed[1].friend = kp(4).peer_id();
    changed[2].at = 6;
    changed[3].node = Some(addr(2));
    changed[4].node = None;
    assert!(verify(&base.by, &offer_bytes(&base), &base.sig));
    for c in changed {
        assert!(!verify(&c.by, &offer_bytes(&c), &c.sig), "{c:?}");
    }
    let ch = sign_choice(&a, &kp(3).peer_id(), &kp(2).peer_id(), &base, true, 5);
    let mut flipped = vec![ch.clone(), ch.clone(), ch.clone()];
    flipped[0].accept = false;
    flipped[1].offer = offer_hash(&changed_offer(&base));
    flipped[2].addr = addr(2).digest().unwrap();
    assert!(verify(&ch.by, &choice_bytes(&ch), &ch.sig));
    for c in flipped {
        assert!(!verify(&c.by, &choice_bytes(&c), &c.sig), "{c:?}");
    }
    assert_ne!(CHOICE_DOMAIN, b"hollow-node-choice1", "an answer that names no offer is not a choice any more");
}

#[test]
fn s3_a_forged_or_altered_statement_is_refused_at_every_gate() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    let mut offer = sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t, Some(addr(1)));
    offer.node = Some(addr(2));
    assert!(matches!(ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &offer, t), Ingested::Refused(_)));
    let mut choice = sign_choice(&owner.d[0], &owner.master(), &w.me.master(), &sign_offer(&w.me.d[0], &w.me.master(), &owner.master(), t, Some(addr(1))), false, t);
    choice.accept = true;
    assert!(matches!(ingest_choice(&w.store, &w.me.master(), &owner.dev(0), &choice, t), Ingested::Refused(_)));
    let mut own = sign_own(&w.me.d[0], &w.me.master(), OwnBody::Default { value: "never".into() }, t);
    own.body = OwnBody::Default { value: "always".into() };
    assert!(matches!(ingest_own(&w.store, &w.me.master(), &w.me.dev(0), &own, t), Ingested::Refused(_)));
}

/// Mutation survivor: our own device forwarding a setting a stranger signed is refused by
/// the signer check alone (the transport is ours).
#[test]
fn s3_a_forwarded_own_setting_by_an_uncounted_signer_is_refused() {
    let _g = guard();
    let w = world(Ident::new(10, 2), &[]);
    let me = w.me.master();
    let s = sign_own(&kp(99), &me, OwnBody::Default { value: "always".into() }, now());
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(1), &s, now()), Ingested::Refused(_)));
    assert_eq!(offer_default(&w.store, &me), "ask");
}

/// Mutation survivor: a health note naming a node we share is still refused from a
/// device of the friend that only waited seven days (the fold places it, authority not).
#[test]
fn s3_health_from_an_uncounted_device_of_a_friend_is_ignored() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let p = kp(19);
    let mut r = owner.roster();
    r.add_consent(roster::sign_consent(&p, &owner.master()));
    r.add_pending(roster::sign_pending(&owner.m, &r.base(), &p.peer_id()));
    let w = world(Ident::new(30, 1), &[&owner]);
    let t = now();
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    w.store.set_roster_seen(&owner.master(), &r.base(), &p.peer_id(), t - 8 * DAY).unwrap();
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&p.peer_id()), owner.master(), "control: the fold places the waiting device");
    ingest_offer(&w.store, &w.me.master(), &owner.dev(0), &sign_offer(&owner.d[0], &owner.master(), &w.me.master(), t, Some(addr(1))), t);
    let note = note(1, "owner", true);
    assert_eq!(take_health(&w.store, &w.me.master(), &p.peer_id(), &note, t), None);
    assert_eq!(take_health(&w.store, &w.me.master(), &owner.dev(0), &note, t).map(|n| n.friend), Some(owner.master()));
}

/// Lead decision: a withdraw to a former friend is kept while B4 may re-send it, then
/// its rows go; a late copy of the older offer our sibling forwards never brings one back.
#[test]
fn s3_withdrawn_offers_to_former_friends_are_forgotten_once_past_the_resend_window() {
    let _g = guard();
    let gone = Ident::new(10, 1);
    let kept = Ident::new(50, 1);
    let w = world(Ident::new(30, 2), &[&gone, &kept]);
    let me = w.me.master();
    let t = now();
    let live = sign_offer(&w.me.d[0], &me, &gone.master(), t - 2, Some(addr(1)));
    record_sent_offer(&w.store, &live);
    let unsent = Ident::new(70, 1);
    crate::node::roster_book::merge_for_test(&w.store, &unsent.roster(), &me, &w.me.dev(0));
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &unsent.master(), t - WITHDRAW_KEEP_MS - 10, Some(addr(2))));
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &kept.master(), t - 2, None));
    w.store.remove_friend(&gone.master()).unwrap();
    assert!(offers_due(&w.store, &me).iter().any(|(f, n, _)| *f == gone.master() && n.is_none()), "a withdraw is due first");
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &gone.master(), t - 1, None));
    forget_withdrawn(&w.store, t);
    assert!(w.store.node_out_get(&gone.master()).is_some(), "kept while B4 may re-send it");
    forget_withdrawn(&w.store, t + WITHDRAW_KEEP_MS + 1);
    assert!(w.store.node_out_get(&gone.master()).is_none(), "forgotten after the window");
    assert!(!w.store.node_out_history_has(&gone.master(), &addr(1).digest().unwrap()));
    assert!(w.store.node_out_get(&kept.master()).is_some(), "control: a current friend's withdraw stays");
    assert!(w.store.node_out_get(&unsent.master()).is_some(), "an old live offer stays until its withdraw is signed");
    assert!(matches!(ingest_offer(&w.store, &me, &w.me.dev(1), &live, t), Ingested::Refused(_)), "a late copy of our older offer");
    assert!(w.store.node_out_get(&gone.master()).is_none());
}

/// Lead decision: a node address reaches only the devices the roster's authority counts:
/// never one admitted only by the seven-day wait (which our fold does place) or a removed one.
#[test]
fn s3_an_endpoint_reaches_only_devices_the_roster_counts() {
    let _g = guard();
    let friend = Ident::new(10, 2);
    let p = kp(19);
    let mut r = friend.roster();
    friend.remove(&mut r, 0, 1);
    r.add_consent(roster::sign_consent(&p, &friend.master()));
    r.add_pending(roster::sign_pending(&friend.m, &r.base(), &p.peer_id()));
    let w = world(Ident::new(30, 1), &[&friend]);
    let t = now();
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    w.store.set_roster_seen(&friend.master(), &r.base(), &p.peer_id(), t - 8 * DAY).unwrap();
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&p.peer_id()), friend.master(), "control: our fold places the waiting device");
    let all = vec![friend.dev(0), friend.dev(1), p.peer_id()];
    assert_eq!(endpoint_audience(&w.store, &friend.master(), all.clone()), vec![friend.dev(0)]);

    let path = w._tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let offer = sign_offer(&w.me.d[0], &w.me.master(), &friend.master(), t, Some(addr(1)));
    let json = |m: crate::node::types::HavenMessage| crate::node::olm_lane::carried_json(&m).unwrap();
    let offer_json = json(crate::node::types::HavenMessage::NodeOffer { stmt: Box::new(offer.clone()) });
    assert_eq!(super::super::node_offer_wire::offer_envelope_audience(&offer_json, &friend.master(), all.clone(), &path, &pass), vec![friend.dev(0)]);
    let choice = sign_choice(&w.me.d[0], &w.me.master(), &friend.master(), &offer, true, t);
    let choice_json = json(crate::node::types::HavenMessage::NodeChoice { stmt: Box::new(choice) });
    assert_eq!(super::super::node_offer_wire::offer_envelope_audience(&choice_json, &friend.master(), all.clone(), &path, &pass), all, "control: other envelopes are untouched");
}

/// Lead decision on N4, own side: our book and own node settings name endpoints, so
/// they reach only our siblings the roster counts, never one that only waited.
#[test]
fn s3_books_and_own_settings_reach_only_counted_siblings() {
    let _g = guard();
    let w = world(Ident::new(30, 2), &[]);
    let me = w.me.master();
    let p = kp(19);
    let mut r = w.me.roster();
    r.add_consent(roster::sign_consent(&p, &me));
    r.add_pending(roster::sign_pending(&w.me.m, &r.base(), &p.peer_id()));
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    w.store.set_roster_seen(&me, &r.base(), &p.peer_id(), now() - 8 * DAY).unwrap();
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&p.peer_id()), me, "control: our fold places the waiting device");
    let own = sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr(1).endpoint, key: addr(1).key, removed: false }, now());
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &own, now()), Ingested::Stored { .. }));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let wire = super::super::node_offer_wire::send_book_to;
    wire(&tx, &p.peer_id(), &me, &w.store);
    wire(&tx, &w.me.dev(1), &me, &w.store);
    let msg = crate::node::types::HavenMessage::NodeBookSync { book: Box::new(NodeBook { own: vec![own], ..Default::default() }) };
    super::super::node_offer_wire::carry_to_counted_own_devices(&tx, &HashMap::new(), &w.store, &me, &w.me.dev(0), &msg);
    let mut to = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let crate::node::ws_client::WsCommand::Carry { device, .. } = cmd {
            to.push(device);
        }
    }
    assert!(to.contains(&w.me.dev(1)), "control: a counted sibling gets both");
    assert_eq!(to.iter().filter(|d| **d == w.me.dev(1)).count(), 2);
    assert!(!to.contains(&p.peer_id()), "the waiting device gets neither");
}

/// In-track fix: past the per-kind cap, a removed sibling's setting goes before any
/// counted device's, so a flood made before its removal cannot outlast the honest one.
#[test]
fn s3_a_removed_siblings_flood_never_evicts_a_counted_setting() {
    let _g = guard();
    let w = world(Ident::new(30, OWN_KEPT_PER_KIND + 1), &[]);
    let me = w.me.master();
    let t = now();
    let set = |dev: usize, at: i64| {
        let s = sign_own(&w.me.d[dev], &me, OwnBody::Default { value: "always".into() }, at);
        assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(dev), &s, t), Ingested::Stored { .. }));
    };
    set(0, t - 1_000);
    set(1, t);
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    for dev in 2..=OWN_KEPT_PER_KIND {
        set(dev, t - 500 + dev as i64);
    }
    let kept: Vec<String> = w.store.node_own_list(KIND_DEFAULT).into_iter().map(|(by, _, _)| by).collect();
    assert_eq!(kept.len(), OWN_KEPT_PER_KIND);
    assert!(kept.contains(&w.me.dev(0)), "the oldest counted setting stays");
    assert!(!kept.contains(&w.me.dev(1)), "the removed sibling's goes first");
}

// e16-s3 hostile review (adopted; `sign_choice` now names the offer it answers)

/// N9 + F8: a withdraw ends consent, so an accept our sibling made for the EARLIER offer
/// (its book, or a late carry from our inbox) must never answer the re-offer of the same
/// address: the person is asked again.
#[test]
fn s3r_a_siblings_old_accept_never_answers_a_reoffer() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 2), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let first = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(0), &first, t), Ingested::Stored { .. }));
    let old_accept = sign_choice(&w.me.d[1], &me, &m, &first, true, t + 1);
    assert_eq!(ingest_choice(&w.store, &me, &w.me.dev(1), &old_accept, t + 1), Ingested::Stored { answer_due: false });
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(0), &sign_offer(&owner.d[0], &m, &me, t + 2, None), t + 2), Ingested::Stored { .. }));
    // The sibling was away for the withdraw; its book still holds the old accept.
    let replay = ingest_choice(&w.store, &me, &w.me.dev(1), &old_accept, t + 3);
    let back = ingest_offer(&w.store, &me, &owner.dev(0), &sign_offer(&owner.d[0], &m, &me, t + 4, Some(addr(1))), t + 4);
    assert_eq!(usable(&w.store, &me, &m, &node_id(&[1; 32])), None, "an accept of the withdrawn offer answers the re-offer (replay: {replay:?})");
    assert_eq!(back, Ingested::Stored { answer_due: true }, "the re-offer must ask again");
}

/// Owner side of the same: a friend's accept of an offer we since withdrew, arriving late,
/// must not mark the re-offer of that address accepted.
#[test]
fn s3r_a_late_accept_of_a_withdrawn_offer_never_answers_the_reoffer() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 1), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let first = sign_offer(&w.me.d[0], &me, &f, t, Some(addr(1)));
    record_sent_offer(&w.store, &first);
    let late = sign_choice(&friend.d[0], &f, &me, &first, true, t + 1);
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &f, t + 2, None));
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &f, t + 3, Some(addr(1))));
    let got = ingest_choice(&w.store, &me, &friend.dev(0), &late, t + 4);
    assert!(
        w.store.node_out_get(&f).and_then(|r| r.choice()).is_none(),
        "an answer to the withdrawn offer was kept for the re-offer ({got:?})",
    );
}

/// F8 for withdraws: a withdraw whose signer the owner later removed must still hold
/// against an OLDER offer (a stale owner device re-sending its row), and the owner side
/// must re-sign such a withdraw the way it re-signs a live offer (B4).
#[test]
fn s3r_a_withdraw_by_a_removed_signer_is_never_undone_by_an_older_offer() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let w = world(Ident::new(30, 1), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let old = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(0), &old, t), Ingested::Stored { .. }));
    assert!(matches!(ingest_offer(&w.store, &me, &owner.dev(1), &sign_offer(&owner.d[1], &m, &me, t + 10, None), t + 10), Ingested::Stored { .. }));
    let mut r = owner.roster();
    owner.remove(&mut r, 0, 1); // the device that withdrew is retired, honestly
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    let got = ingest_offer(&w.store, &me, &owner.dev(0), &old, t + 20);
    assert_eq!(
        w.store.node_in_get(&m).and_then(|r| r.offer()).and_then(|o| o.node),
        None,
        "an older offer revived the withdrawn node ({got:?})",
    );
}

#[test]
fn s3r_the_owner_resigns_a_withdraw_whose_signer_it_removed() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 2), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    record_sent_offer(&w.store, &sign_offer(&w.me.d[1], &me, &f, t, None));
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    let due = offers_due(&w.store, &me);
    assert!(due.iter().any(|(fr, node, _)| *fr == f && node.is_none()), "the withdraw by a removed device is re-signed: {due:?}");
}

// e16-s3 fix round

/// S2, N5: past B4's re-send window a withdraw is neither re-signed for a removed
/// signer nor re-sent; inside it, it is re-sent (control).
#[test]
fn s3_a_withdraw_past_the_keep_window_is_neither_resigned_nor_resent() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 2), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let resend = super::super::node_offer_wire::resend_for;
    record_sent_offer(&w.store, &sign_offer(&w.me.d[1], &me, &f, t - WITHDRAW_KEEP_MS - 1_000, None));
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert!(offers_due(&w.store, &me).is_empty(), "an old withdraw is not re-signed");
    assert!(resend(&w.store, &f, t).is_none(), "nor re-sent");
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &f, t - 1_000, None));
    assert!(resend(&w.store, &f, t).is_some(), "control: a young withdraw is re-sent");
    assert!(resend(&w.store, &f, t + WITHDRAW_KEEP_MS + 1_001).is_none(), "until the window ends");
}

/// S1: an answer a sibling made before the offer itself reached this device names that
/// offer, so it answers it when it lands; nobody is asked twice.
#[test]
fn s3_a_siblings_answer_that_beat_its_offer_answers_it() {
    let _g = guard();
    let owner = Ident::new(10, 1);
    let w = world(Ident::new(30, 2), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let offer = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    let choice = sign_choice(&w.me.d[1], &me, &m, &offer, true, t + 1);
    assert_eq!(ingest_choice(&w.store, &me, &w.me.dev(1), &choice, t + 1), Ingested::Stored { answer_due: false });
    assert_eq!(ingest_offer(&w.store, &me, &owner.dev(0), &offer, t + 2), Ingested::Stored { answer_due: false });
    assert_eq!(usable(&w.store, &me, &m, &nid(1)), Some(addr(1)));
}

/// S1: an answer counts only for the offer statement held now, so a re-signed offer of
/// the same address (its signer removed) is asked about again, on every read the app uses.
#[test]
fn s3_an_answer_counts_only_for_the_offer_held_now() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let w = world(Ident::new(30, 1), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let first = sign_offer(&owner.d[1], &m, &me, t, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(1), &first, t);
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &first, true, t + 1));
    assert!(w.store.node_in_get(&m).as_ref().and_then(current_choice).is_some(), "control: answered");
    let mut r = owner.roster();
    owner.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    let resign = sign_offer(&owner.d[0], &m, &me, t + 2, Some(addr(1)));
    assert_eq!(ingest_offer(&w.store, &me, &owner.dev(0), &resign, t + 2), Ingested::Stored { answer_due: true });
    assert_eq!(ingest_offer(&w.store, &me, &owner.dev(0), &resign, t + 3), Ingested::Held { reanswer: None }, "no answer to send back");
    assert!(w.store.node_in_get(&m).as_ref().and_then(current_choice).is_none());
    assert_eq!(usable(&w.store, &me, &m, &nid(1)), None);
    assert_eq!(unanswered(&w.store), vec![resign]);
}

/// N1: nobody is asked about, and no default answers, an offer whose signer we no longer
/// count or whose owner we blocked.
#[test]
fn s3_only_offers_a_counted_signer_made_are_asked_about() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let other = Ident::new(50, 1);
    let w = world(Ident::new(30, 1), &[&owner, &other]);
    let (t, me) = (now(), w.me.master());
    let by_d1 = sign_offer(&owner.d[1], &owner.master(), &me, t, Some(addr(1)));
    let theirs = sign_offer(&other.d[0], &other.master(), &me, t, Some(addr(2)));
    ingest_offer(&w.store, &me, &owner.dev(1), &by_d1, t);
    ingest_offer(&w.store, &me, &other.dev(0), &theirs, t);
    assert_eq!(unanswered(&w.store).len(), 2, "control: both are asked about");
    let mut r = owner.roster();
    owner.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert_eq!(unanswered(&w.store), vec![theirs], "a removed signer's offer is never asked about");
    crate::node::blocklist::block(&other.master());
    assert!(unanswered(&w.store).is_empty(), "nor a blocked owner's");
    crate::node::blocklist::clear_for_test();
}

/// N7: an own setting older than the one its signer holds takes nothing: it notes no node.
#[test]
fn s3_an_older_own_setting_replay_notes_no_node() {
    let _g = guard();
    let w = world(Ident::new(10, 1), &[]);
    let (t, me) = (now(), w.me.master());
    let node = |n: u8| OwnBody::Node { endpoint: addr(n).endpoint, key: addr(n).key, removed: false };
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, node(1), t), t), Ingested::Stored { .. }));
    let replay = sign_own(&w.me.d[0], &me, node(2), t - 10);
    assert_eq!(ingest_own(&w.store, &me, &w.me.dev(0), &replay, t), Ingested::Held { reanswer: None });
    let seen: Vec<String> = w.store.node_seen_list(t).into_iter().map(|r| r.endpoint).collect();
    assert_eq!(seen, vec![addr(1).endpoint], "the replay's node is no target");
}

/// N3: our book carries the answers friends gave our offers, so a newly linked sibling
/// knows them without waiting for the daily re-send.
#[test]
fn s3_owner_siblings_learn_friends_answers_from_the_book() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 2), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let offer = sign_offer(&w.me.d[0], &me, &f, t, Some(addr(1)));
    record_sent_offer(&w.store, &offer);
    let choice = sign_choice(&friend.d[0], &f, &me, &offer, true, t + 1);
    assert_eq!(ingest_choice(&w.store, &me, &friend.dev(0), &choice, t + 1), Ingested::Stored { answer_due: false });
    let pages = book_pages(&w.store);
    let sibling = world(Ident::new(10, 2), &[&friend]);
    for p in &pages {
        ingest_book(&sibling.store, &me, &w.me.dev(0), p, t + 2);
    }
    assert_eq!(sibling.store.node_out_get(&f).as_ref().and_then(current_choice), Some(choice));
    assert!(super::super::node_offer_wire::resend_for(&w.store, &f, t).is_none(), "an answered offer is not re-sent");
}

/// S4: a friend can claim we offered a node we never did; that is shown at most once per
/// friend a day, in the app and the push fetch alike.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_foreign_offer_alerts_at_most_once_a_day_per_friend() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let other = Ident::new(50, 1);
    let w = world(Ident::new(10, 1), &[&friend, &other]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let path = w._tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let never = sign_offer(&w.me.d[0], &me, &other.master(), t, Some(addr(20)));
    let msg = crate::node::types::HavenMessage::NodeChoice { stmt: Box::new(sign_choice(&other.d[0], &other.master(), &me, &never, true, t)) };
    super::super::node_offer_wire::fetch_keep(&w.store, &me, &other.dev(0), &msg, t + 10);
    assert!(!record_foreign_node_offer(&w.store, &other.master(), now()), "the push fetch recorded it: the app shares its day");
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    for i in 0..3 {
        let never = sign_offer(&w.me.d[0], &me, &f, t, Some(addr(9 + i)));
        let claim = sign_choice(&friend.d[0], &f, &me, &never, true, t + i as i64);
        super::super::node_offer_wire::on_choice(&tx, &me, &friend.dev(0), claim, t + 10, &path, &pass).await;
    }
    let mut alerts = 0;
    while let Ok(ev) = rx.try_recv() {
        alerts += usize::from(matches!(ev, crate::node::types::NetworkEvent::NodeForeignOffer { .. }));
    }
    assert_eq!(alerts, 1, "one alert for the friend's three claims");
    assert!(record_foreign_node_offer(&w.store, &f, now() + DAY + 1), "a day later it is news again");
}

/// B9, F1: what the push fetch kept and the app must act on is noted for the app's
/// start: an offer to answer, or one the owner re-sent that we answered (our answer goes
/// again, once a day per owner).
#[test]
fn s3_the_push_fetch_notes_offers_the_app_must_answer() {
    let _g = guard();
    let owner = Ident::new(110, 1);
    let stranger = Ident::new(50, 1);
    let w = world(Ident::new(30, 1), &[&owner]);
    crate::node::roster_book::merge_for_test(&w.store, &stranger.roster(), &w.me.master(), &w.me.dev(0));
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let offer = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    let keep = |o: &NodeOfferStmt, from: &str| {
        let msg = crate::node::types::HavenMessage::NodeOffer { stmt: Box::new(o.clone()) };
        super::super::node_offer_wire::fetch_keep(&w.store, &me, from, &msg, t + 10);
    };
    keep(&sign_offer(&stranger.d[0], &stranger.master(), &me, t, Some(addr(2))), &stranger.dev(0));
    assert!(dirty_owners(&w.store).is_empty(), "a stranger's offer notes nothing");
    keep(&offer, &owner.dev(0));
    assert_eq!(dirty_owners(&w.store), vec![m.clone()], "an offer to answer");
    assert_eq!(take_offer_dirty(&w.store), vec![m.clone()]);
    assert!(dirty_owners(&w.store).is_empty(), "taken once");
    let choice = sign_choice(&w.me.d[0], &me, &m, &offer, true, t + 1);
    record_own_choice(&w.store, &choice);
    keep(&offer, &owner.dev(0));
    let outs = super::super::node_offer_wire::reanswers_after_fetch(&w.store, t + 20);
    let sent: Vec<(String, bool)> = outs
        .iter()
        .map(|o| match o {
            super::super::node_offer_wire::Out::ToIdentity { master, json } => (master.clone(), json.contains(&choice.sig)),
            _ => (String::new(), false),
        })
        .collect();
    assert_eq!(sent, vec![(m, true)], "our answer goes to the owner again");
    assert!(dirty_owners(&w.store).is_empty());
}

/// N6: an offer we answered, re-sent through our own sibling, brings our answer back to
/// the OWNER's counted devices, never to the sibling that carried it.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes tests vs the global resolver
async fn s3_a_reanswer_goes_to_the_owners_devices_not_the_forwarder() {
    let _g = guard();
    let owner = Ident::new(120, 2);
    let w = world(Ident::new(30, 2), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let path = w._tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let offer = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(0), &offer, t);
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &offer, true, t + 1));
    let (ev, _ev_rx) = tokio::sync::mpsc::channel(16);
    let (ws, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
    super::super::node_offer_wire::on_offer(&ev, &ws, &HashMap::new(), &w.me.d[0], &me, &w.me.dev(1), offer, t + 2, &path, &pass).await;
    let mut to = Vec::new();
    while let Ok(cmd) = ws_rx.try_recv() {
        if let crate::node::ws_client::WsCommand::Carry { device, .. } = cmd {
            to.push(device);
        }
    }
    to.sort();
    let mut want = vec![owner.dev(0), owner.dev(1)];
    want.sort();
    assert_eq!(to, want, "the owner's devices get our answer, the forwarding sibling does not");
}

/// N4: the periodic pass signs offers only on the lowest counted device of ours online;
/// an uncounted or removed device never does, and never holds a counted one back.
#[test]
fn s3_only_the_lowest_counted_online_device_signs_periodic_offers() {
    let _g = guard();
    let w = world(Ident::new(30, 3), &[]);
    let me = w.me.master();
    let leads = super::super::node_offer_wire::leads_offers;
    let (low, high) = if w.me.dev(1) < w.me.dev(2) { (1, 2) } else { (2, 1) };
    let (low_id, high_id) = (w.me.dev(low), w.me.dev(high));
    let online = |d: &str| HashMap::from([(format!("inbox:{me}"), std::collections::HashSet::from([d.to_string()]))]);
    assert!(leads(&w.store, &online(&high_id), &me, &low_id), "the lowest leads");
    assert!(!leads(&w.store, &online(&low_id), &me, &high_id), "a higher one waits while the lowest is online");
    assert!(leads(&w.store, &HashMap::new(), &me, &high_id), "alone, it leads");
    assert!(!leads(&w.store, &HashMap::new(), &me, &kp(99).peer_id()), "an uncounted device never leads");
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, low);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert!(leads(&w.store, &online(&low_id), &me, &high_id), "a removed lower device online holds nobody back");
    assert!(!leads(&w.store, &HashMap::new(), &me, &low_id), "and leads nothing itself");
}

/// Gate 1b: our withdraw holds against an older offer of ours a sibling forwards, after
/// the device that withdrew was removed.
#[test]
fn s3_our_withdraw_holds_against_a_siblings_older_offer() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 2), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let older = sign_offer(&w.me.d[0], &me, &f, t, Some(addr(1)));
    record_sent_offer(&w.store, &older);
    record_sent_offer(&w.store, &sign_offer(&w.me.d[1], &me, &f, t + 10, None));
    let mut r = w.me.roster();
    w.me.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert_eq!(ingest_offer(&w.store, &me, &w.me.dev(0), &older, t + 20), Ingested::Held { reanswer: None });
    assert_eq!(w.store.node_out_get(&f).and_then(|r| r.offer()).and_then(|o| o.node), None);
}

/// S1, friend side: an answer to the offer held now replaces one to an earlier offer of
/// the same address, whatever their stamps (only answers to one offer are compared).
#[test]
fn s3_an_answer_to_the_held_offer_wins_over_one_to_an_older_offer() {
    let _g = guard();
    let owner = Ident::new(10, 2);
    let w = world(Ident::new(30, 2), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let first = sign_offer(&owner.d[1], &m, &me, t, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(1), &first, t);
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &first, true, t + 100));
    let mut r = owner.roster();
    owner.remove(&mut r, 0, 1);
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    let resign = sign_offer(&owner.d[0], &m, &me, t + 2, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(0), &resign, t + 2);
    let sibling = sign_choice(&w.me.d[1], &me, &m, &resign, true, t + 50);
    assert_eq!(ingest_choice(&w.store, &me, &w.me.dev(1), &sibling, t + 50), Ingested::Stored { answer_due: false });
    assert_eq!(usable(&w.store, &me, &m, &nid(1)), Some(addr(1)));
}

/// S1, owner side: the friend's answer to our re-signed offer replaces its answer to the
/// offer it replaced, whatever their stamps.
#[test]
fn s3_owner_side_answer_to_the_resigned_offer_replaces_the_old_one() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 2), &[&friend]);
    let (t, me, f) = (now(), w.me.master(), friend.master());
    let first = sign_offer(&w.me.d[1], &me, &f, t, Some(addr(1)));
    record_sent_offer(&w.store, &first);
    let old = sign_choice(&friend.d[0], &f, &me, &first, true, t + 100);
    assert_eq!(ingest_choice(&w.store, &me, &friend.dev(0), &old, t + 100), Ingested::Stored { answer_due: false });
    let resign = sign_offer(&w.me.d[0], &me, &f, t + 2, Some(addr(1)));
    record_sent_offer(&w.store, &resign);
    assert!(w.store.node_out_get(&f).as_ref().and_then(current_choice).is_none(), "the old answer is not an answer to this offer");
    let new = sign_choice(&friend.d[0], &f, &me, &resign, false, t + 50);
    assert_eq!(ingest_choice(&w.store, &me, &friend.dev(0), &new, t + 50), Ingested::Stored { answer_due: false });
    assert_eq!(w.store.node_out_get(&f).as_ref().and_then(current_choice), Some(new));
}

/// N7: a setting the per-kind cap drops the moment it lands took nothing: no node noted.
#[test]
fn s3_a_setting_trimmed_at_once_notes_no_node() {
    let _g = guard();
    let w = world(Ident::new(30, OWN_KEPT_PER_KIND + 1), &[]);
    let (t, me) = (now(), w.me.master());
    let node = |n: u8| OwnBody::Node { endpoint: addr(n).endpoint, key: addr(n).key, removed: false };
    for dev in 1..=OWN_KEPT_PER_KIND {
        let s = sign_own(&w.me.d[dev], &me, node(1), t + dev as i64);
        assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(dev), &s, t + 100), Ingested::Stored { .. }));
    }
    let oldest = sign_own(&w.me.d[0], &me, node(2), t - 1_000);
    assert_eq!(ingest_own(&w.store, &me, &w.me.dev(0), &oldest, t + 100), Ingested::Held { reanswer: None });
    assert!(!w.store.node_seen_list(t).iter().any(|r| r.endpoint == addr(2).endpoint), "a dropped setting names no node");
}

/// B9: the push fetch's note holds each owner once, only well-formed ids, and at most
/// 256 owners, so a burst of offers never grows it without bound.
#[test]
fn s3_the_dirty_note_holds_each_owner_once_and_is_bounded() {
    let _g = guard();
    let w = world(Ident::new(30, 1), &[]);
    let one = kp(140).peer_id();
    note_offer_dirty(&w.store, &one);
    note_offer_dirty(&w.store, &one);
    note_offer_dirty(&w.store, "not,a peer id");
    assert_eq!(dirty_owners(&w.store), vec![one], "once, and nothing malformed");
    for i in 0..300u32 {
        let mut seed = [7u8; 32];
        seed[..4].copy_from_slice(&i.to_be_bytes());
        note_offer_dirty(&w.store, &NativeKeypair::from_secret_bytes(&seed).peer_id());
    }
    assert_eq!(dirty_owners(&w.store).len(), 256);
}

/// N4: a device of ours the fold places only because it waited seven days is online
/// and has the lowest id: it never holds a counted device back from signing.
#[test]
fn s3_a_waiting_device_online_holds_no_counted_device_back() {
    let _g = guard();
    let w = world(Ident::new(30, 2), &[]);
    let me = w.me.master();
    let lowest = w.me.dev(0).min(w.me.dev(1));
    let p = (150u8..=255).map(kp).find(|k| k.peer_id() < lowest).expect("a lower device id");
    let mut r = w.me.roster();
    r.add_consent(roster::sign_consent(&p, &me));
    r.add_pending(roster::sign_pending(&w.me.m, &r.base(), &p.peer_id()));
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    w.store.set_roster_seen(&me, &r.base(), &p.peer_id(), now() - 8 * DAY).unwrap();
    crate::node::roster_book::merge_for_test(&w.store, &r, &me, &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&p.peer_id()), me, "control: our fold places it");
    let online = HashMap::from([(format!("inbox:{me}"), std::collections::HashSet::from([p.peer_id()]))]);
    assert!(super::super::node_offer_wire::leads_offers(&w.store, &online, &me, &lowest));
}

/// S8: the F10 alert stays up until the person dismisses it on this device, and a later
/// report (the next day's) raises it again.
#[test]
fn s8_a_foreign_offer_alert_holds_until_dismissed() {
    let _g = guard();
    let friend = Ident::new(30, 1);
    let w = world(Ident::new(10, 1), &[&friend]);
    let (f, t) = (friend.master(), now());
    assert!(!foreign_offer_alert(&w.store, &f), "nothing reported, no alert");
    assert!(record_foreign_node_offer(&w.store, &f, t));
    assert!(foreign_offer_alert(&w.store, &f), "a report raises it");
    assert!(!foreign_offer_alert(&w.store, &Ident::new(50, 1).master()), "only for the friend who reported");
    dismiss_foreign_offer_alert(&w.store, &f);
    assert!(!foreign_offer_alert(&w.store, &f), "dismissed");
    assert!(!record_foreign_node_offer(&w.store, &f, t + 1000), "the same day records nothing new");
    assert!(!foreign_offer_alert(&w.store, &f));
    assert!(record_foreign_node_offer(&w.store, &f, t + DAY + 1));
    assert!(foreign_offer_alert(&w.store, &f), "the next report raises it again");
}

/// UI F1 (S8 review): "Stop offering" one friend under "All friends" leaves out only that
/// friend; every other friend, and one befriended later, still gets an offer.
#[test]
fn s8_all_friends_leaves_out_only_the_friends_named() {
    let _g = guard();
    let b = Ident::new(31, 1);
    let c = Ident::new(51, 1);
    let d = Ident::new(71, 1);
    let w = world(Ident::new(11, 1), &[&b, &c]);
    let (t, me) = (now(), w.me.master());
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr(1).endpoint, key: addr(1).key, removed: false }, t), t);
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![b.master()], left_out: None }, t + 1), t + 1);
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]), "b is left out, c is not");
    w.store.save_friend(&d.master(), "accepted", "outgoing", t).unwrap();
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master(), d.master()]), "a later friend gets an offer");
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "none".into(), picks: vec![c.master()], left_out: None }, t + 2), t + 2);
    assert!(grantees(&w.store, &me).is_empty(), "nobody means nobody, whatever the list");
}

/// Lead decision (S8 review): an unanswered offer notifies ONCE, not again every day;
/// only a new offer (after a decline, or a changed one) notifies again. The note and the
/// profile row stay until answered.
#[test]
fn s8_an_offer_notifies_once_until_a_new_offer() {
    use crate::node::node_offer_wire::defaults_due;
    let _g = guard();
    let owner = Ident::new(13, 1);
    let w = world(Ident::new(33, 1), &[&owner]);
    let (t, m, me) = (now(), owner.master(), w.me.master());
    let first = sign_offer(&owner.d[0], &m, &me, t, Some(addr(1)));
    ingest_offer(&w.store, &me, &owner.dev(0), &first, t);
    let ask = |at: i64| defaults_due(&w.store, &w.me.d[0], &me, "", "", at).1;
    assert_eq!(ask(t), vec![m.clone()], "the first look notifies");
    assert!(ask(t + 2 * DAY).is_empty(), "the same offer never notifies again");
    assert_eq!(unanswered(&w.store), vec![first.clone()], "it still waits for an answer");
    // "Not now", then the owner offers again: a new offer, a new notification.
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &first, false, t + 1));
    let again = sign_offer(&owner.d[0], &m, &me, t + 2, Some(addr(2)));
    ingest_offer(&w.store, &me, &owner.dev(0), &again, t + 2);
    assert_eq!(ask(t + 4 * DAY), vec![m.clone()], "a new offer notifies");
    assert!(ask(t + 6 * DAY).is_empty());
}

/// F3 (S8 review): Test connection refreshes this device's own view; only the leading
/// device's tap may tell friends, and only as its hourly look (R-SN-31).
#[test]
fn s8_test_connection_tells_friends_only_from_the_leader_hourly() {
    use crate::node::node_offer_wire::{test_due, test_tells_friends};
    let (lead, other) = ("s8-test-lead", "s8-test-other");
    crate::node::blob_place::forget_health_for_test(lead);
    crate::node::blob_place::forget_health_for_test(other);
    let t = 1_900_000_000_000;
    assert!(!test_tells_friends(false, other, t), "a device that does not lead never tells friends");
    assert!(test_tells_friends(true, other, t), "and its tap spent nothing of the hourly look");
    assert!(test_tells_friends(true, lead, t));
    assert!(!test_tells_friends(true, lead, t + 30 * 60 * 1000), "at most hourly");
    assert!(test_tells_friends(true, lead, t + 61 * 60 * 1000));
    assert!(test_due(lead, t));
    assert!(!test_due(lead, t + 5_000), "a second tap re-reads the last look");
    assert!(test_due(lead, t + 11_000));
    assert!(test_due(other, t + 5_000), "per device");
}

// e16-s9fix: BUG F, each grants choice keeps its own list.

/// The UI reads the grants and sends both lists back on every change: All friends with b
/// left out, then Picked friends (c), then All friends again keeps b left out; so does a
/// stop at Nobody. Before S9 a switch kept only the new mode's list, so b got the node.
#[test]
fn s9_switching_grants_modes_keeps_the_left_out_list() {
    let _g = guard();
    let b = Ident::new(32, 1);
    let c = Ident::new(52, 1);
    let w = world(Ident::new(12, 1), &[&b, &c]);
    let (t, me) = (now(), w.me.master());
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr(1).endpoint, key: addr(1).key, removed: false }, t), t);
    let set = |mode: &str, at: i64, edit: &dyn Fn(&mut GrantLists)| {
        let mut g = grants(&w.store, &me);
        edit(&mut g);
        let body = grants_body(mode.into(), g.picks, g.left_out);
        assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, body, at), at), Ingested::Stored { .. }));
    };
    set("all", t + 1, &|g| g.left_out = vec![b.master()]);
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]));
    set("picked", t + 2, &|g| g.picks = vec![c.master()]);
    assert_eq!(grants(&w.store, &me), GrantLists { mode: "picked".into(), picks: vec![c.master()], left_out: vec![b.master()] });
    set("all", t + 3, &|_| {});
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]), "b stays left out after Picked friends");
    set("none", t + 4, &|_| {});
    assert!(grantees(&w.store, &me).is_empty());
    set("all", t + 5, &|_| {});
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]), "b stays left out after Nobody");
    set("picked", t + 6, &|_| {});
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]), "the picks came back too");
}

/// A grants statement signed before both lists were kept verifies with its old bytes and
/// keeps its meaning (under `all` its one list is the left out); the second list is signed
/// whenever present, so dropping or editing it breaks the signature.
#[test]
fn s9_both_grants_lists_are_signed_and_an_older_statement_keeps_its_meaning() {
    let _g = guard();
    let b = Ident::new(33, 1);
    let c = Ident::new(53, 1);
    let w = world(Ident::new(14, 1), &[&b, &c]);
    let (t, me) = (now(), w.me.master());
    ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, OwnBody::Node { endpoint: addr(1).endpoint, key: addr(1).key, removed: false }, t), t);

    let legacy = sign_own(&w.me.d[0], &me, OwnBody::Grants { mode: "all".into(), picks: vec![b.master()], left_out: None }, t + 1);
    let json = serde_json::to_string(&legacy).unwrap();
    assert!(!json.contains("left_out"), "an older statement's JSON is unchanged: {json}");
    let mut old = Vec::new();
    lp(&mut old, b"all");
    old.extend_from_slice(&1u32.to_be_bytes());
    lp(&mut old, b.master().as_bytes());
    assert_eq!(legacy.body.canonical(), old, "an older statement's signed bytes are unchanged");
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &legacy, t + 1), Ingested::Stored { .. }));
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]), "its one list under all is who is left out");

    let empty = grants_body("all".into(), vec![b.master()], vec![]);
    assert_ne!(empty.canonical(), legacy.body.canonical(), "an empty second list is still signed");
    let mut stripped = sign_own(&w.me.d[0], &me, grants_body("all".into(), vec![], vec![c.master()]), t + 2);
    stripped.body = OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: None };
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &stripped, t + 2), Ingested::Refused(_)), "the list cannot be dropped");
    let mut edited = sign_own(&w.me.d[0], &me, grants_body("all".into(), vec![], vec![c.master()]), t + 2);
    edited.body = OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: Some(vec![]) };
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &edited, t + 2), Ingested::Refused(_)), "nor emptied");
    let unsorted = sign_own(
        &w.me.d[0],
        &me,
        OwnBody::Grants { mode: "all".into(), picks: vec![], left_out: Some({ let mut l = vec![b.master(), c.master()]; l.sort(); l.reverse(); l }) },
        t + 3,
    );
    assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &unsorted, t + 3), Ingested::Refused(_)), "the left out are shape-checked");
    assert_eq!(grantees(&w.store, &me), BTreeSet::from([c.master()]), "nothing refused moved the grants");
}

// e16-s9fix: a friend's health notes (Vitalik, Dec 11: the link never lags behind them).

const MIN: i64 = 60 * 1000;

/// Our node `addr(1)` offered to the friend `f` and theirs `addr(2)` offered to us.
fn both_offer(w: &World, f: &Ident, t: i64) {
    let me = w.me.master();
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &f.master(), t, Some(addr(1))));
    ingest_offer(&w.store, &me, &f.dev(0), &sign_offer(&f.d[0], &f.master(), &me, t, Some(addr(2))), t);
}

fn note(node: u8, side: &str, ok: bool) -> NodeHealthNote {
    NodeHealthNote { addr: addr(node).digest().unwrap(), side: side.into(), ok, age_ms: 0 }
}

/// The lag Vitalik named: a download that works right after a failure must be heard.
#[test]
fn s9_a_health_note_that_changes_the_answer_is_always_heard() {
    let _g = guard();
    let f = Ident::new(14, 2);
    let w = world(Ident::new(34, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    let take = |dev: usize, n: &NodeHealthNote, at: i64| take_health(&w.store, &me, &f.dev(dev), n, at);
    let told = Some(HealthNews { friend: m.clone(), wait_ms: 0 });
    let reach = |n: u8| link_health(&m, "friend", Some(&addr(n)));

    assert_eq!(take(0, &note(1, "friend", false), t), told);
    assert_eq!(reach(1), Some(false));
    assert_eq!(take(0, &note(2, "owner", true), t + 1), told, "the other side has an answer of its own");
    assert_eq!(take(0, &note(1, "friend", true), t + 2), told, "it works seconds after it failed");
    assert_eq!(reach(1), Some(true));
    assert_eq!(take(0, &note(1, "friend", true), t + 3), None, "a repeat moves nothing");
    assert_eq!(take(1, &note(1, "friend", false), t + 4), told, "another device could not reach it");
    assert_eq!(take(0, &note(1, "friend", true), t + 5), told, "a change is judged against the shown answer, not the device's own last word");
    assert_eq!(reach(1), Some(true));
    assert_eq!(link_health(&m, "owner", Some(&addr(2))), Some(true));
}

/// An answer is about one node: after our node changes, the old one's says nothing, and
/// the same verdict on the new one is news.
#[test]
fn s9_a_health_answer_is_about_the_node_offered_now() {
    let _g = guard();
    let f = Ident::new(15, 1);
    let w = world(Ident::new(35, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    assert!(take_health(&w.store, &me, &f.dev(0), &note(1, "friend", false), t).is_some());
    let shown = || crate::api::storage_node::link_for_test(&w.store, &me, &m).their_friend_ok;
    assert_eq!(shown(), Some(false));
    record_sent_offer(&w.store, &sign_offer(&w.me.d[0], &me, &m, t + 1, Some(addr(3))));
    assert_eq!(shown(), None, "nothing is known of the new node yet");
    assert!(take_health(&w.store, &me, &f.dev(0), &note(1, "friend", true), t + 2).is_none(), "a note on the old node");
    assert!(take_health(&w.store, &me, &f.dev(0), &note(3, "friend", false), t + 3).is_some());
    assert_eq!(shown(), Some(false));
}

/// A friend flapping for hours moves our screen a bounded number of times, and whenever it
/// stops, the last answer is on screen within ten minutes.
#[test]
fn s9_a_flapping_friend_is_paced_and_its_last_answer_always_lands() {
    let _g = guard();
    let f = Ident::new(16, 1);
    let w = world(Ident::new(36, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    for (flips, every) in [(1, 7_000), (4, 7_000), (5, 7_000), (37, 7_000), (600, 7_000), (90, 4 * MIN)] {
        health_book().lock().unwrap().clear();
        let (mut shown, mut owed, mut notices, mut ok) = (None, None::<i64>, Vec::new(), false);
        let last = t + (flips - 1) * every;
        let mut at = t;
        while at <= last + HEALTH_NOTICE_MS {
            if owed.is_some_and(|due| due <= at) {
                owed = None;
                health_notice_left(&m, "friend");
                (shown, _) = (link_health(&m, "friend", Some(&addr(1))), notices.push(at));
            }
            if at <= last && (at - t) % every == 0 {
                ok = !ok;
                if let Some(n) = take_health(&w.store, &me, &f.dev(0), &note(1, "friend", ok), at) {
                    assert!(n.wait_ms as i64 <= HEALTH_NOTICE_MS && owed.is_none(), "one notice waits, never long");
                    if n.wait_ms == 0 {
                        (shown, _) = (link_health(&m, "friend", Some(&addr(1))), notices.push(at));
                    } else {
                        owed = Some(at + n.wait_ms as i64);
                    }
                }
            }
            at += 1_000;
        }
        assert_eq!(shown, Some(ok), "{flips} flips every {every} ms: the last answer is on screen");
        assert!(owed.is_none(), "nothing is left waiting");
        for a in &notices {
            let hour = notices.iter().filter(|b| (*a..*a + 60 * MIN).contains(*b)).count();
            assert!(hour <= 10, "{hour} notices in an hour");
        }
        if flips <= 4 {
            assert_eq!(notices.len() as i64, flips, "the first few show at once");
        }
    }
}

/// A notice that never left (its timer died with a stopped node) and a clock set back
/// neither silence a link nor stretch the wait.
#[test]
fn s9_a_lost_notice_or_a_clock_set_back_never_silences_a_link() {
    let _g = guard();
    let f = Ident::new(17, 1);
    let w = world(Ident::new(37, 1), &[&f]);
    let (t, me) = (now(), w.me.master());
    both_offer(&w, &f, t);
    let mut ok = false;
    let mut flip = |at: i64| {
        ok = !ok;
        take_health(&w.store, &me, &f.dev(0), &note(1, "friend", ok), at).map(|n| n.wait_ms as i64)
    };
    for i in 0..HEALTH_NOTICE_BURST {
        assert_eq!(flip(t + i), Some(0));
    }
    let wait = flip(t + 10).expect("a notice is due");
    assert!(wait > 0 && wait <= HEALTH_NOTICE_MS);
    assert_eq!(flip(t + 20), None, "that one covers this change too");
    assert!(flip(t + 10 + wait).is_some(), "it never left: this change asks again");
    let back = flip(t - 40 * DAY).expect("the clock was set back");
    assert!(back <= HEALTH_NOTICE_MS, "{back}");
}

/// Every gate comes before the book: nothing refused moves an answer, spends a notice or
/// takes a place in it, and links of former friends give theirs up.
#[test]
fn s9_a_refused_health_note_spends_nothing_and_the_book_is_bounded() {
    let _g = guard();
    let f = Ident::new(18, 1);
    let blocked = Ident::new(58, 1);
    let stranger = Ident::new(78, 1);
    let w = world(Ident::new(38, 1), &[&f, &blocked]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    crate::node::roster_book::merge_for_test(&w.store, &stranger.roster(), &me, &w.me.dev(0));
    both_offer(&w, &f, t);
    both_offer(&w, &blocked, t);
    crate::node::blocklist::block(&blocked.master());
    health_book().lock().unwrap().clear();
    let refused = |sender: &str, n: &NodeHealthNote| assert_eq!(take_health(&w.store, &me, sender, n, t), None, "{sender} {n:?}");
    for ok in [true, false] {
        for side in ["friend", "owner"] {
            refused(&stranger.dev(0), &note(1, side, ok));
            refused(&blocked.dev(0), &note(if side == "friend" { 1 } else { 2 }, side, ok));
            refused(&w.me.dev(0), &note(1, side, ok));
            refused(&f.dev(0), &note(7, side, ok));
        }
        refused(&f.dev(0), &note(2, "friend", ok));
        refused(&f.dev(0), &note(1, "both", ok));
    }
    crate::node::blocklist::clear_for_test();
    assert!(health_book().lock().unwrap().is_empty(), "nothing refused took a place");

    {
        let mut book = health_book().lock().unwrap();
        for i in 0..HEALTH_LINKS {
            book.insert((format!("former-{i}"), "friend".into()), HeardHealth::default());
        }
        book.insert((m.clone(), "owner".into()), HeardHealth { addr: addr(2).digest().unwrap(), ok: true, ..Default::default() });
    }
    assert!(take_health(&w.store, &me, &f.dev(0), &note(1, "friend", true), t).is_some());
    assert_eq!(health_book().lock().unwrap().len(), 2, "only links of friends stay");
    assert_eq!(link_health(&m, "owner", Some(&addr(2))), Some(true), "a friend's answer is kept");
}

/// The end state through the real handler: after a burst of flips the events are few, and
/// one more comes within ten minutes, when the book already reads the last answer.
#[tokio::test(start_paused = true)]
#[allow(clippy::await_holding_lock)]
async fn s9_the_link_event_follows_the_last_health_answer() {
    use crate::node::types::NetworkEvent;
    let _g = guard();
    let f = Ident::new(19, 1);
    let w = world(Ident::new(39, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    let path = w._tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    for i in 0..13 {
        let n = note(1, "friend", i % 2 == 0);
        crate::node::node_offer_wire::on_health(&tx, &me, &f.dev(0), n, &path, &"ab".repeat(32)).await;
    }
    let mut at_once = 0;
    while let Ok(e) = rx.try_recv() {
        assert!(matches!(e, NetworkEvent::NodeLinkChanged { peer } if peer == m));
        at_once += 1;
    }
    assert_eq!(at_once, HEALTH_NOTICE_BURST);
    let late = tokio::time::timeout(std::time::Duration::from_millis(HEALTH_NOTICE_MS as u64 + 1), rx.recv()).await;
    assert!(matches!(late, Ok(Some(NetworkEvent::NodeLinkChanged { peer })) if peer == m), "the last answer is announced");
    assert_eq!(link_health(&m, "friend", Some(&addr(1))), Some(true));
    let more = tokio::time::timeout(std::time::Duration::from_secs(7200), rx.recv()).await;
    assert!(more.is_err(), "one notice covers the rest");
    // That notice has left, though this wall clock never moved: the next change gets its own.
    crate::node::node_offer_wire::on_health(&tx, &me, &f.dev(0), note(1, "friend", false), &path, &"ab".repeat(32)).await;
    let next = tokio::time::timeout(std::time::Duration::from_millis(HEALTH_NOTICE_MS as u64 + 1), rx.recv()).await;
    assert!(matches!(next, Ok(Some(NetworkEvent::NodeLinkChanged { .. }))), "a change after the notice is announced too");
    // A notice still to come never holds a stopped node's event stream open.
    crate::node::node_offer_wire::on_health(&tx, &me, &f.dev(0), note(1, "friend", true), &path, &"ab".repeat(32)).await;
    drop(tx);
    let closing = tokio::time::Instant::now();
    assert_eq!(rx.recv().await.map(|_| ()), None);
    assert!(closing.elapsed().is_zero(), "it closed at once, not when the notice was due");
}

// e16-s9fix, the fix round.

/// Review P1-1: the owner moves the same node to a public address. What a friend said of
/// the old address says nothing of the new one, and neither does a note about the old one
/// that was on its way when the node moved.
#[test]
fn s9_a_verdict_on_the_old_address_does_not_outlive_the_move() {
    let _g = guard();
    let f = Ident::new(15, 1);
    let w = world(Ident::new(35, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    let take = |n: &NodeHealthNote, at: i64| take_health(&w.store, &me, &f.dev(0), n, at).is_some();
    let link = || {
        let l = crate::api::storage_node::link_for_test(&w.store, &me, &m);
        (l.they_accepted, l.their_friend_ok)
    };
    assert!(take(&note(1, "friend", false), t));
    let moved = NodeAddr { key: addr(1).key, endpoint: "https://public.example.org/".into() };
    let offer = sign_offer(&w.me.d[0], &me, &m, t + 1, Some(moved.clone()));
    record_sent_offer(&w.store, &offer);
    let yes = sign_choice(&f.d[0], &m, &me, &offer, true, t + 2);
    assert!(matches!(ingest_choice(&w.store, &me, &f.dev(0), &yes, t + 2), Ingested::Stored { .. }));
    assert_eq!(link(), (Some(true), None), "never tried at the new address");
    assert!(!take(&note(1, "friend", true), t + 3), "a note on its way during the move is about the old address");
    // Found, by its age, before the last word on the old address: the two never compete.
    let there = NodeHealthNote { addr: moved.digest().unwrap(), age_ms: 10, ..note(1, "friend", false) };
    assert!(take(&there, t + 4), "the same answer about the new address is news");
    assert_eq!(link().1, Some(false));
    assert!(!take(&NodeHealthNote { addr: String::new(), ..there }, t + 5), "a note that names no address counts for none");
}

/// A verdict told late never replaces one found after it: of a phone and a laptop that
/// disagree, what was found last stands, whichever reaches us last.
#[test]
fn s9_a_verdict_told_late_never_replaces_a_newer_one() {
    let _g = guard();
    let f = Ident::new(20, 2);
    let w = world(Ident::new(40, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    let take = |dev: usize, ok: bool, age_ms: u64, at: i64| take_health(&w.store, &me, &f.dev(dev), &NodeHealthNote { age_ms, ..note(1, "friend", ok) }, at).is_some();
    let shown = || link_health(&m, "friend", Some(&addr(1)));
    assert!(take(0, false, 5_000, t), "one we were away for is heard");
    assert!(!take(1, true, 9_000, t + 1), "found before it, told after it");
    assert_eq!(shown(), Some(false));
    assert!(take(1, true, 100, t + 2));
    assert!(!take(1, true, 0, t + 1_000), "a repeat moves nothing on screen");
    assert!(!take(0, false, 500, t + 1_100), "but it is the newest find now");
    assert_eq!(shown(), Some(true));
    assert!(!take(0, false, u64::MAX, t + 1_200));
    assert!(take(0, false, 0, t + 1_300), "a find of this moment always lands");
    assert!(take(0, true, 60_000, t - 40 * DAY), "the clock was set back: the held one outranks nothing");
}

/// The age is the sender's word. However it is crafted, the find it dates is never later
/// than now, so it neither pins its answer against a later find nor undoes a newer one.
#[test]
fn s9_a_crafted_age_neither_pins_an_answer_nor_undoes_a_newer_one() {
    let _g = guard();
    let f = Ident::new(21, 2);
    let w = world(Ident::new(41, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    let shown_after = |dev: usize, ok: bool, age_ms: u64, at: i64| {
        take_health(&w.store, &me, &f.dev(dev), &NodeHealthNote { age_ms, ..note(1, "friend", ok) }, at);
        link_health(&m, "friend", Some(&addr(1)))
    };
    let absurd = [u64::MAX, i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX - t as u64, t as u64 + 1, 2 * t as u64];
    for age in absurd {
        forget_heard_for_test();
        for i in 0..10 {
            assert_eq!(shown_after(0, false, 0, t + i * 1_000), Some(false), "always found just now, it says");
        }
        assert_eq!(shown_after(1, true, 500, t + 10_000), Some(true), "found after the last of them");
        assert_eq!(shown_after(0, false, age, t + 11_000), Some(true), "{age}: no newer than what is held");
        assert_eq!(shown_after(0, true, age, t + 11_000), Some(true));
        assert_eq!(shown_after(0, false, 5_000, t + 11_000), Some(true), "{age}: and it lowered no bar");
        assert_eq!(shown_after(0, false, 1_000, t + 11_000), Some(false), "control: a later find lands");

        forget_heard_for_test();
        assert_eq!(shown_after(0, false, age, t), Some(false), "all we know so far");
        assert_eq!(shown_after(1, true, 6 * 60 * MIN as u64, t + 1), Some(true), "{age}: any real find replaces it");
    }
}

/// The friends' devices online now, in one room, for the sending half.
fn on_screen(devices: &[String]) -> HashMap<String, std::collections::HashSet<String>> {
    HashMap::from([("room".to_string(), devices.iter().cloned().collect())])
}

/// An Olm account with a session to each of `devices`.
fn sessions_with(devices: &[String]) -> crate::crypto::OlmManager {
    let mut olm = crate::crypto::OlmManager::new();
    for d in devices {
        let mut theirs = crate::crypto::OlmManager::new();
        let otk = theirs.generate_one_time_key();
        olm.create_outbound_session(d, &theirs.identity_key_base64(), &otk).unwrap();
    }
    olm
}

/// The health notes a pass sent, as (device, side, ok, address digest, age in minutes),
/// sorted.
fn notes_sent(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::node::ws_client::WsCommand>) -> Vec<(String, String, bool, String, u64)> {
    use crate::node::types::{HavenMessage, MessageEnvelope};
    let mut sent = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let crate::node::ws_client::WsCommand::Carry { device, json, .. } = cmd else { panic!("only carried notes") };
        let Ok(MessageEnvelope::Carried { msg, .. }) = serde_json::from_str(&json) else { panic!("a carried envelope") };
        let HavenMessage::NodeHealth { note } = *msg else { panic!("a health note") };
        sent.push((device, note.side, note.ok, note.addr, note.age_ms / MIN as u64));
    }
    sent.sort();
    sent
}

/// Who hears a download's verdict kept for the node's owner: each of its counted devices
/// once, as it comes on screen, and nobody once we stopped using that node at that address.
#[test]
fn s9_a_kept_verdict_goes_to_the_owner_only_while_we_use_its_node() {
    use crate::node::{blob_place, blocklist, node_offer_wire::send_health};
    let _g = guard();
    let o = Ident::new(80, 3);
    let w = world(Ident::new(90, 1), &[&o]);
    let mut r = o.roster();
    o.remove(&mut r, 0, 2);
    // A device the master key let in by waiting: placed under the owner, counted for nothing.
    let waited = kp(89);
    r.add_consent(roster::sign_consent(&waited, &o.master()));
    r.add_pending(roster::sign_pending(&o.m, &r.base(), &waited.peer_id()));
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    w.store.set_roster_seen(&o.master(), &r.base(), &waited.peer_id(), now() - 8 * DAY).unwrap();
    crate::node::roster_book::merge_for_test(&w.store, &r, &w.me.master(), &w.me.dev(0));
    assert_eq!(crate::node::resolver::resolve(&waited.peer_id()), o.master(), "control: it is placed");
    let (t, me, dev, m) = (now(), w.me.master(), w.me.dev(0), o.master());
    let offer = |at: i64, node: NodeAddr| {
        let s = sign_offer(&o.d[0], &m, &me, at, Some(node));
        assert!(matches!(ingest_offer(&w.store, &me, &o.dev(0), &s, at), Ingested::Stored { .. }));
        s
    };
    let answer = |s: &NodeOfferStmt, accept: bool, at: i64| record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, s, accept, at));
    let first = offer(t, addr(1));
    answer(&first, true, t + 1);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let all: Vec<String> = (0..3).map(|i| o.dev(i)).chain([waited.peer_id()]).collect();
    let mut pass = |on: &[String], olm: &crate::crypto::OlmManager| {
        send_health(&tx, &on_screen(on), olm, &w.store, &me, &dev, Some(&m));
        notes_sent(&mut rx)
    };
    let olm = sessions_with(&all);
    let told = |i: usize, node: &NodeAddr| (o.dev(i), "friend".to_string(), false, node.digest().unwrap(), 3);
    blob_place::forget_health_for_test(&dev);
    blob_place::keep_health(&dev, blob_place::HealthSend { addr: addr(1), ok: false, owner: Some(m.clone()) }, t - 3 * MIN);

    assert_eq!(pass(&[], &olm), [], "nobody is there");
    assert_eq!(pass(&all[..1], &sessions_with(&[])), [], "no session yet: not sent, and not counted as heard");
    assert_eq!(pass(&all[..1], &olm), [told(0, &addr(1))]);
    assert_eq!(pass(&all, &olm), [told(1, &addr(1))], "the second device too; the first heard it, the removed one and the one that waited never do");
    assert_eq!(pass(&all, &olm), [], "coming and going repeats nothing");

    let again = || {
        blob_place::forget_health_for_test(&dev);
        blob_place::keep_health(&dev, blob_place::HealthSend { addr: addr(1), ok: false, owner: Some(m.clone()) }, t - 3 * MIN);
    };
    again();
    blocklist::block(&m);
    assert_eq!(pass(&all, &olm), [], "a blocked friend");
    blocklist::clear_for_test();
    w.store.save_friend(&m, "removed", "outgoing", t).unwrap();
    assert_eq!(pass(&all, &olm), [], "a former friend");
    w.store.save_friend(&m, "accepted", "outgoing", t).unwrap();
    assert_eq!(pass(&all[..1], &olm).len(), 1, "control");
    again();
    answer(&first, false, t + 2);
    assert_eq!(pass(&all, &olm), [], "we said no to that node");
    let moved = offer(t + 3, NodeAddr { key: addr(1).key, endpoint: "https://moved.example.com/".into() });
    answer(&moved, true, t + 4);
    assert_eq!(pass(&all, &olm), [], "we use it at another address now");
    blob_place::forget_health_for_test(&dev);
}

/// The other direction: our look at our own node goes to a friend that accepted it as it
/// comes on screen, only from our leading device, and to nobody else.
#[test]
fn s9_a_kept_look_at_our_node_goes_to_a_friend_that_was_away() {
    use crate::node::{blob_place, node_offer_wire::send_health};
    let _g = guard();
    let (f, g) = (Ident::new(100, 1), Ident::new(110, 1));
    let w = world(Ident::new(120, 2), &[&f, &g]);
    let (t, me, node) = (now(), w.me.master(), addr(1));
    let own = [
        OwnBody::Node { endpoint: node.endpoint.clone(), key: node.key.clone(), removed: false },
        grants_body("all".into(), vec![], vec![]),
    ];
    for b in own {
        assert!(matches!(ingest_own(&w.store, &me, &w.me.dev(0), &sign_own(&w.me.d[0], &me, b, t), t), Ingested::Stored { .. }));
    }
    for (friend, accept) in [(&f, true), (&g, false)] {
        let s = sign_offer(&w.me.d[0], &me, &friend.master(), t, Some(node.clone()));
        record_sent_offer(&w.store, &s);
        let c = sign_choice(&friend.d[0], &friend.master(), &me, &s, accept, t + 1);
        assert!(matches!(ingest_choice(&w.store, &me, &friend.dev(0), &c, t + 1), Ingested::Stored { .. }));
    }
    let friends = [f.dev(0), g.dev(0)];
    let olm = sessions_with(&friends);
    let (low, high) = if w.me.dev(0) < w.me.dev(1) { (w.me.dev(0), w.me.dev(1)) } else { (w.me.dev(1), w.me.dev(0)) };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut pass = |device: &str, sibling: &str, only: Option<&str>| {
        let on: Vec<String> = friends.iter().cloned().chain([sibling.to_string()]).collect();
        send_health(&tx, &on_screen(&on), &olm, &w.store, &me, device, only);
        notes_sent(&mut rx)
    };
    for d in [&low, &high] {
        blob_place::forget_health_for_test(d);
        blob_place::keep_health(d, blob_place::HealthSend { addr: node.clone(), ok: false, owner: None }, now() - 2 * MIN);
    }
    assert_eq!(pass(&high, &low, None), [], "our other device leads");
    assert_eq!(pass(&low, &high, Some(&g.master())), [], "g said no");
    assert_eq!(pass(&low, &high, Some(&f.master())), [(f.dev(0), "owner".to_string(), false, node.digest().unwrap(), 2)]);
    assert_eq!(pass(&low, &high, None), [], "f heard it, and a pass over everyone adds nobody");
    for d in [&low, &high] {
        blob_place::forget_health_for_test(d);
    }
}

/// An arrival asks for a pass only in our DM room with that friend and only while a device
/// of theirs has something to hear, so many friends coming online at once ask for little.
#[test]
fn s9_only_an_arrival_with_something_to_hear_asks_for_a_pass() {
    use crate::node::{blob_place, node_offer_wire::health_for_arrivals, types::NodeCommand};
    let _g = guard();
    let (o, other) = (Ident::new(130, 2), Ident::new(140, 1));
    let w = world(Ident::new(150, 2), &[&o, &other]);
    let (me, dev) = (w.me.master(), w.me.dev(0));
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let room = crate::node::dm_room::dm_room_code(&me, &o.master());
    let mut arrive = |devices: &[String], room: &str| {
        health_for_arrivals(&tx, &me, &dev, devices.iter(), room);
        rx.try_recv().ok().map(|c| match c {
            NodeCommand::NodeHealthMissed { friend } => friend,
            other => panic!("{}", other.kind()),
        })
    };
    blob_place::forget_health_for_test(&dev);
    assert_eq!(arrive(&[o.dev(0)], &room), None, "nothing was found of their node");
    let bad = blob_place::HealthSend { addr: addr(1), ok: false, owner: Some(o.master()) };
    blob_place::keep_health(&dev, bad.clone(), now());
    assert_eq!(arrive(&[w.me.dev(1), o.dev(0)], &room), Some(o.master()));
    assert_eq!(arrive(&[w.me.dev(1)], &room), None, "our own device");
    assert_eq!(arrive(&[o.dev(0)], "server-room"), None, "another room");
    let theirs = crate::node::dm_room::dm_room_code(&me, &other.master());
    assert_eq!(arrive(&[other.dev(0)], &theirs), None, "a friend it does not concern");
    blob_place::note_health_told(&dev, &o.dev(0), &bad, now());
    assert_eq!(arrive(&[o.dev(0)], &room), None, "it heard it: coming back asks nothing");
    assert_eq!(arrive(&[o.dev(0), o.dev(1)], &room), Some(o.master()), "its second device did not");
    blob_place::forget_health_for_test(&dev);
}

/// Review P2-2: a sibling's change of who may use the node, or of what happens to offers,
/// re-reads this device's views: the next press here signs what they show back whole.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn s9_a_siblings_grants_change_refreshes_this_devices_views() {
    use crate::node::types::NetworkEvent;
    let _g = guard();
    let x = Ident::new(52, 1);
    let w = world(Ident::new(12, 2), &[&x]);
    let (t, me) = (now(), w.me.master());
    let path = w._tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let changes = [grants_body("all".into(), vec![], vec![x.master()]), OwnBody::Default { value: "never".into() }];
    for body in changes {
        let book = NodeBook { own: vec![sign_own(&w.me.d[1], &me, body, t)], ..Default::default() };
        for news in [true, false] {
            crate::node::node_offer_wire::on_book(&tx, &me, &w.me.dev(1), book.clone(), t, &path, &"ab".repeat(32)).await;
            let told = matches!(rx.try_recv(), Ok(NetworkEvent::OwnNodeChanged { by_device }) if by_device == w.me.dev(1));
            assert_eq!(told, news, "a page that changes nothing says nothing");
        }
    }
    let offer = sign_offer(&x.d[0], &x.master(), &me, t, Some(addr(2)));
    let book = NodeBook { own: vec![sign_own(&w.me.d[1], &me, OwnBody::Default { value: "never".into() }, t)], offers: vec![offer], ..Default::default() };
    crate::node::node_offer_wire::on_book(&tx, &me, &w.me.dev(1), book, t, &path, &"ab".repeat(32)).await;
    assert!(matches!(rx.try_recv(), Ok(NetworkEvent::NodeLinkChanged { peer }) if peer == x.master()), "only the friend's offer is news");
    assert_eq!((grants(&w.store, &me).left_out, offer_default(&w.store, &me)), (vec![x.master()], "never".to_string()), "control: they landed");
}

/// Review P2-4: the node stops and starts again in one process while a notice is owed. The
/// new one announces the last answer at its start, and the changes after it as ever.
#[tokio::test(start_paused = true)]
#[allow(clippy::await_holding_lock)]
async fn s9_a_restarted_node_announces_the_answer_its_last_run_owed() {
    use crate::node::node_offer_wire::{announce_owed_health, on_health};
    use crate::node::types::NetworkEvent;
    let _g = guard();
    let f = Ident::new(19, 1);
    let w = world(Ident::new(39, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    forget_heard_for_test();
    let path = w._tmp.path().join("node_offer.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    for i in 0..=HEALTH_NOTICE_BURST {
        on_health(&tx, &me, &f.dev(0), note(1, "friend", i % 2 == 0), &path, &pass).await;
    }
    drop((tx, rx));
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    announce_owed_health(&tx);
    assert!(matches!(rx.try_recv(), Ok(NetworkEvent::NodeLinkChanged { peer }) if peer == m), "the answer owed at the stop");
    assert!(rx.try_recv().is_err(), "once");
    on_health(&tx, &me, &f.dev(0), note(1, "friend", false), &path, &pass).await;
    let got = tokio::time::timeout(std::time::Duration::from_millis(HEALTH_NOTICE_MS as u64 + 1), rx.recv()).await;
    assert!(matches!(got, Ok(Some(NetworkEvent::NodeLinkChanged { .. }))), "and a change after the start");
}

// e16-late

/// P2-3: the owner's word that their node is down stands until it worked for us since; a word
/// found after that stands again.
#[test]
fn e16late_a_download_that_worked_outlives_an_older_no() {
    let _g = guard();
    let f = Ident::new(17, 1);
    let w = world(Ident::new(37, 1), &[&f]);
    let (t, me, m) = (now(), w.me.master(), f.master());
    both_offer(&w, &f, t);
    let since = |worked: i64| link_health_since(&m, "owner", Some(&addr(2)), worked);
    assert_eq!(since(0), None, "nothing heard");
    assert!(take_health(&w.store, &me, &f.dev(0), &note(2, "owner", false), t).is_some());
    assert_eq!((since(0), since(t - 1), since(t)), (Some(false), Some(false), Some(false)), "it worked before that");
    assert_eq!(since(t + 1), None, "it works for us now");
    take_health(&w.store, &me, &f.dev(0), &note(2, "owner", false), t + 5);
    assert_eq!(since(t + 1), Some(false), "down again, found after");
    assert!(take_health(&w.store, &me, &f.dev(0), &note(2, "owner", true), t + 6).is_some());
    assert_eq!(since(t + 9), Some(true), "their yes needs no word of ours");

    // As the profile reads it, once we accepted their offer and downloaded from it.
    let offer = w.store.node_in_get(&m).and_then(|r| r.offer()).expect("their offer");
    record_own_choice(&w.store, &sign_choice(&w.me.d[0], &me, &m, &offer, true, t + 1));
    assert!(take_health(&w.store, &me, &f.dev(0), &NodeHealthNote { age_ms: 0, ..note(2, "owner", false) }, t + 7).is_some());
    let shown = || {
        let l = crate::api::storage_node::link_for_test(&w.store, &me, &m);
        (l.their_owner_ok, l.we_reach_theirs)
    };
    assert_eq!(shown(), (Some(false), None));
    std::thread::sleep(std::time::Duration::from_millis(30));
    crate::node::hbp_client::note_worked(&crate::node::hbp_client::NodeTarget { addr: addr(2), own: false });
    assert_eq!(shown(), (None, Some(true)));
}
