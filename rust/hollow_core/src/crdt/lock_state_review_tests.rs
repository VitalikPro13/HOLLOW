//! Hostile review of e15/a260-budget (HOL-SEC-260, session A families).

use super::*;
use crate::identity::native_identity::NativeKeypair;
use crate::node::join_lock::{mint_owner_base, mint_successor, NewLock};

fn hlc(ms: u64) -> HlcTimestamp {
    HlcTimestamp { physical_ms: ms, counter: 0, actor: "o".into() }
}

fn door(l: &NewLock) -> JoinSecret {
    JoinSecret(hex::encode(l.door.as_slice()))
}

fn server() -> (NativeKeypair, NativeKeypair, String, String) {
    let owner = NativeKeypair::from_secret_bytes(&[1; 32]);
    let device = NativeKeypair::from_secret_bytes(&[11; 32]);
    let nonce = "00112233445566778899aabbccddeeff".to_string();
    let server = crate::crdt::anchor::derive_server_id(&owner.peer_id(), &nonce);
    (owner, device, nonce, server)
}

/// A mod holding the base's change key folds two successors of the base, siblings of
/// the relay's tip, with no door and change keys that sort below the tip's. The chain
/// every member republishes still ends at the tip (its door is held), but the fold now
/// keeps only the two siblings' change keys: every grant of the tip is gone.
#[test]
fn review_two_doorless_siblings_evict_the_tips_grants() {
    let (owner, device, nonce, server) = server();
    let o = owner.peer_id();
    let base = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
    let tip = mint_successor(&server, &base.link, &base.change, &o, &device).unwrap();
    let mut lock = JoinLockState::default();
    lock.apply(&base.link, Some(&door(&base)), &BTreeMap::new(), &hlc(1), &o);
    let staff = format!("{o}/{}", device.peer_id());
    lock.apply(&tip.link, Some(&door(&tip)), &BTreeMap::from([(staff.clone(), "grant-of-tip".to_string())]), &hlc(2), &o);
    assert_eq!(lock.grants_for(&tip.link.change, &staff).len(), 1, "precondition: the tip's grant is held");

    let mut siblings = Vec::new();
    for _ in 0..10_000 {
        let s = mint_successor(&server, &base.link, &base.change, "12D3KooWMod", &device).unwrap();
        if s.link.change < tip.link.change {
            siblings.push(s);
        }
        if siblings.len() == 2 {
            break;
        }
    }
    assert_eq!(siblings.len(), 2, "precondition: two siblings sorting below the tip");
    for (i, s) in siblings.iter().enumerate() {
        lock.apply(&s.link, None, &BTreeMap::new(), &hlc(3 + i as u64), &o);
    }
    assert_eq!(lock.chain().last(), Some(&tip.link), "the chain members republish still ends at the tip");
    assert!(lock.change_kept(&tip.link.change), "REVIEW: the tip's change key is no longer kept");
    assert_eq!(lock.grants_for(&tip.link.change, &staff).len(), 1, "REVIEW: the tip's grants were evicted");
}

/// One mod files keys under the owner and three staff identities whose device part sorts
/// before any real device id, eight per holder per op (`join_lock_allowed`'s cap): the
/// owner's "first eight keys" are then the mod's garbage and the owner's real device
/// ranks out with the rest.
#[test]
fn review_garbage_keys_under_the_owner_push_out_its_real_device() {
    let (owner, device, nonce, server) = server();
    let o = owner.peer_id();
    let base = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
    let mut lock = JoinLockState::default();
    let real = format!("{o}/{}", device.peer_id());
    // The owner's keeper files its own device's grant (an op the owner authored).
    lock.apply_op(&base.link, Some(&door(&base)), &BTreeMap::from([(real.clone(), "real-owner-grant".to_string())]), &hlc(1), &o, true);
    let holders = [o.clone(), "12D3KooWModA".to_string(), "12D3KooWModB".to_string(), "12D3KooWModC".to_string()];
    let mut g = 0;
    for round in 0..8 {
        let mut grants = BTreeMap::new();
        for h in &holders {
            for i in 0..8 {
                g += 1;
                grants.insert(format!("{h}/0{:03}", round * 8 + i), format!("junk-{g}"));
            }
        }
        lock.apply(&base.link, None, &grants, &hlc(10 + round as u64), &o);
    }
    assert!(lock.grant_keys(&base.link.change).count() >= MAX_GRANT_KEYS, "precondition: the cap is full");
    assert!(!lock.grants_for(&base.link.change, &real).is_empty(), "REVIEW: the owner's real device lost its grant");
}

/// A grant string folded under a key, evicted, then folded again by a later op: the
/// fold is not a function of the op set. A replica that folds from a checkpoint holding
/// B and C and then takes the late A and D keeps a different grant under the key than a
/// replica that folds A, B, D, C in clock order from the start.
#[test]
fn review_a_replayed_grant_string_folds_differently_on_a_base() {
    let (owner, device, nonce, server) = server();
    let o = owner.peer_id();
    let base = mint_owner_base(&server, 1, &owner, Some(&nonce), &device).unwrap();
    let key = "12D3KooWModA/12D3KooWModADevice".to_string();
    let op = |g: &str| BTreeMap::from([(key.clone(), g.to_string())]);
    let (a, b, c, d) = ((op("g1"), hlc(10)), (op("g2"), hlc(20)), (op("g1"), hlc(30)), (op("g4"), hlc(25)));
    let fresh = || {
        let mut l = JoinLockState::default();
        l.apply(&base.link, Some(&door(&base)), &BTreeMap::new(), &hlc(1), &o);
        l
    };
    let mut full = fresh();
    for (g, at) in [&a, &b, &d, &c] {
        full.apply(&base.link, None, g, at, &o);
    }
    let mut on_base = fresh();
    for (g, at) in [&b, &c] {
        on_base.apply(&base.link, None, g, at, &o);
    }
    // A late op the base decides is left out of every fold from it; the rest fold on top.
    for (g, at) in [&a, &d] {
        if !on_base.decides(&base.link, None, g, at, &o, false) {
            on_base.apply(&base.link, None, g, at, &o);
        }
    }
    assert_eq!(
        on_base.grants_for(&base.link.change, &key),
        full.grants_for(&base.link.change, &key),
        "REVIEW: the two replicas keep different grants under one key"
    );
}
