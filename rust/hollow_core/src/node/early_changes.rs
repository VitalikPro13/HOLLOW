//! A change that came before the post it is about, because that post still waits for its turn
//! (`frame_hold`): a reaction, or the author's edit, card or deletion from another device. No
//! row here takes it yet, and dropped it would leave the post standing as if nobody had
//! touched it. It waits, opened, and goes to the handler every live change goes to.
//!
//! It is judged twice: when it comes, by every gate that needs no row (one refused then is
//! refused for good), and by the whole handler at its turn, its date still held to when its
//! own frame was sealed. In between it goes the moment one of those gates closes. It waits
//! only for the frames that were there when it came, so a flooder that goes on posting holds
//! it no longer than those take: 51 s at most.

use std::collections::{HashMap, VecDeque};

use tokio::sync::mpsc;

use super::frame_budget::FrameBudget;
use super::frame_hold::FrameHold;
use super::history_peek::{Peeked, ShownCache};
use super::message_ops;
use super::swarm::BoxedStep;
use super::types::{MessageEnvelope, NetworkEvent};
use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use crate::storage::messages::{StampLimit, is_row_message_id};

/// Changes one person may have waiting, and bytes over everybody.
const MAX_A_PERSON: usize = 256;
const MAX_BYTES: usize = 1 << 20;
/// What a waiting change weighs besides its own bytes.
const OVERHEAD: usize = 256;
/// Changes handed over in one look: each costs a signature check and a store write.
const A_LOOK: usize = 10;
/// The author's changes to one post handed over with it.
const WITH_ITS_POST: usize = 16;

/// Who sent a change: the device, and the person it speaks for.
#[derive(Clone, Copy)]
pub(crate) struct Sender<'a> {
    pub(crate) device: &'a str,
    pub(crate) master: &'a str,
}

pub(crate) struct EarlyChange {
    sid: String,
    cid: String,
    mid: String,
    topic: String,
    device: String,
    master: String,
    /// When its frame was sealed.
    sealed_ms: i64,
    /// The newest frame of its topic that waited when it came.
    behind: u64,
    weight: usize,
    envelope: MessageEnvelope,
}

#[derive(Default)]
pub(crate) struct EarlyChanges {
    /// In the order they came.
    waiting: VecDeque<EarlyChange>,
}

impl EarlyChanges {
    pub(crate) fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Keep `change`. Past its person's count that person loses its newest, past the whole
    /// bound whoever holds the most does.
    fn push(&mut self, change: EarlyChange) {
        let newcomer = change.master.clone();
        self.waiting.push_back(change);
        while let Some(whose) = self.who_gives_one_up(&newcomer) {
            let Some(newest) = self.waiting.iter().rposition(|c| c.master == whose) else { return };
            self.waiting.remove(newest);
            hollow_log!("[HOLLOW-SYNC] Too many changes wait for their posts: the newest of {whose} dropped");
        }
    }

    fn who_gives_one_up(&self, newcomer: &str) -> Option<String> {
        if self.waiting.iter().filter(|c| c.master == newcomer).count() > MAX_A_PERSON {
            return Some(newcomer.to_string());
        }
        let mut held: HashMap<&str, usize> = HashMap::new();
        for c in &self.waiting {
            *held.entry(c.master.as_str()).or_default() += c.weight;
        }
        if held.values().sum::<usize>() <= MAX_BYTES {
            return None;
        }
        held.into_iter().max_by_key(|(_, weight)| *weight).map(|(who, _)| who.to_string())
    }

    /// The changes `author` made to its own post `mid`, which is about to land.
    pub(crate) fn take_of(&mut self, sid: &str, mid: &str, author: &str) -> Vec<EarlyChange> {
        let mut taken = Vec::new();
        let mut at = 0;
        while at < self.waiting.len() && taken.len() < WITH_ITS_POST {
            let c = &self.waiting[at];
            if c.mid == mid && c.sid == sid && c.master == author {
                taken.extend(self.waiting.remove(at));
            } else {
                at += 1;
            }
        }
        taken
    }

    /// The changes nothing is ahead of any more, a few a look; those `stands` turns down go.
    fn due(&mut self, hold: &FrameHold, stands: impl Fn(&EarlyChange) -> bool) -> Vec<EarlyChange> {
        self.waiting.retain(|c| {
            let stands = stands(c);
            if !stands {
                hollow_log!("[HOLLOW-SECURITY] Dropped a change to {} by {} that waited for its post: no longer allowed", c.mid, c.master);
            }
            stands
        });
        let mut due = Vec::new();
        let mut at = 0;
        while at < self.waiting.len() && due.len() < A_LOOK {
            let c = &self.waiting[at];
            if hold.waits_up_to(&c.sid, &c.topic, c.behind) {
                at += 1;
            } else {
                due.extend(self.waiting.remove(at));
            }
        }
        due
    }
}

/// (server, channel, post) of a change to a channel post.
fn target(envelope: &MessageEnvelope) -> Option<(&str, &str, &str)> {
    match envelope {
        MessageEnvelope::EditMessage { mid, sid: Some(sid), cid: Some(cid), .. }
        | MessageEnvelope::LinkPreviewSet { mid, sid: Some(sid), cid: Some(cid), .. }
        | MessageEnvelope::DeleteMessage { mid, sid: Some(sid), cid: Some(cid), .. }
        | MessageEnvelope::AddReaction { mid, sid: Some(sid), cid: Some(cid), .. }
        | MessageEnvelope::RemoveReaction { mid, sid: Some(sid), cid: Some(cid), .. } => Some((sid.as_str(), cid.as_str(), mid.as_str())),
        _ => None,
    }
}

/// Whether a change by `from` in `cid` is allowed now as far as that shows without the row it
/// names: `from` is a device its person's roster counts, of a member who sees the channel,
/// as we do, and may still change things in it (a mute never stops taking something back).
fn may_stand(envelope: &MessageEnvelope, from: Sender<'_>, state: &ServerState, cid: &str, local_master: &str) -> bool {
    let now = crate::crdt::hlc::wall_clock_ms();
    let takes_back = matches!(envelope, MessageEnvelope::DeleteMessage { .. } | MessageEnvelope::RemoveReaction { .. });
    !super::resolver::disowns(from.master, from.device)
        && !super::resolver::is_revoked(from.device)
        && state.is_member(from.master)
        && state.can_see_channel_at(from.master, cid, now)
        && state.can_see_channel(local_master, cid)
        && (takes_back || message_ops::live_channel_change_refusal(state, from.master, cid, now).is_none())
}

/// Whether `envelope` was kept here to wait for its post: it changes one we do not hold, in
/// a channel whose frames wait. `false` = its handler takes it now, one that is not allowed
/// now included.
#[allow(clippy::too_many_arguments)]
pub(crate) fn keep(
    budget: &mut FrameBudget,
    envelope: &MessageEnvelope,
    bytes: usize,
    from: Sender<'_>,
    sealed_ms: i64,
    server_states: &HashMap<String, ServerState>,
    shown: &ShownCache,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    if budget.limiter.hold().front().is_none() {
        return false;
    }
    // No row ever has an id of another shape, which may be of any size.
    let Some((sid, cid, mid)) = target(envelope).filter(|(_, _, mid)| is_row_message_id(Some(mid))) else { return false };
    let Some(state) = server_states.get(sid) else { return false };
    let topic = super::ring_auth::topic(state, cid);
    let Some(behind) = budget.limiter.hold().newest_of(sid, &topic) else { return false };
    if !may_stand(envelope, from, state, cid, local_master) || shown.get(sid, cid, mid).is_some() {
        return false;
    }
    let no_row = crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|store| !store.channel_message_exists(mid));
    if !no_row {
        return false;
    }
    hollow_log!("[HOLLOW-SYNC] A change to {mid} by {} came before the post: it waits for it", from.device);
    budget.early.push(EarlyChange {
        sid: sid.to_string(),
        cid: cid.to_string(),
        mid: mid.to_string(),
        topic,
        device: from.device.to_string(),
        master: from.master.to_string(),
        sealed_ms,
        behind,
        weight: OVERHEAD + bytes,
        envelope: envelope.clone(),
    });
    true
}

/// What the handlers need besides the change itself.
pub(crate) struct Hands<'a> {
    pub(crate) keypair: &'a NativeKeypair,
    pub(crate) server_states: &'a HashMap<String, ServerState>,
    pub(crate) shown: &'a mut ShownCache,
    pub(crate) local_master: &'a str,
    pub(crate) db_path: &'a str,
    pub(crate) db_passphrase: &'a str,
}

/// The state `change` is judged by, while it may still stand.
fn standing<'s>(change: &EarlyChange, server_states: &'s HashMap<String, ServerState>, local_master: &str) -> Option<&'s ServerState> {
    let from = Sender { device: &change.device, master: &change.master };
    server_states.get(&change.sid).filter(|state| may_stand(&change.envelope, from, state, &change.cid, local_master))
}

/// `change` to its live handler, which judges it as it would one that just came.
async fn hand_over(change: EarlyChange, event_tx: &mpsc::Sender<NetworkEvent>, hands: &mut Hands<'_>) {
    let state = standing(&change, hands.server_states, hands.local_master);
    if state.is_none() {
        return;
    }
    let (signer, sealed_ms) = (change.master.as_str(), change.sealed_ms);
    let limit = StampLimit::live(sealed_ms);
    let (keypair, path, pass) = (hands.keypair, hands.db_path, hands.db_passphrase);
    let peeked = Some(Peeked { shown: &mut *hands.shown, local_master: hands.local_master });
    match change.envelope {
        MessageEnvelope::EditMessage { mid, text, ts, sig, pk, sid, cid, dev } => {
            message_ops::handle_envelope_edit_message(event_tx, keypair, state, signer, mid, text, ts, sig, pk, sid, cid, dev, limit, peeked, path, pass).await;
        }
        MessageEnvelope::LinkPreviewSet { mid, lp, ts, sig, pk, sid, cid, dev } => {
            message_ops::handle_envelope_link_preview_set(
                event_tx, state, signer, hands.local_master, mid, lp, ts, sig, pk, sid, cid, dev, sealed_ms, path, pass,
            )
            .await;
        }
        MessageEnvelope::DeleteMessage { mid, ts, sig, pk, sid, cid, dev } => {
            message_ops::handle_envelope_delete_message(event_tx, keypair, state, signer, mid, ts, sig, pk, sid, cid, dev, limit, peeked, path, pass).await;
        }
        MessageEnvelope::AddReaction { mid, emoji, ts, sig, pk, sid, cid, dev } => {
            message_ops::handle_envelope_add_reaction(event_tx, keypair, state, signer, mid, emoji, ts, sig, pk, sid, cid, dev, limit, path, pass).await;
        }
        MessageEnvelope::RemoveReaction { mid, emoji, ts, sig, pk, sid, cid, dev } => {
            message_ops::handle_envelope_remove_reaction(event_tx, keypair, state, signer, mid, emoji, ts, sig, pk, sid, cid, dev, limit, path, pass).await;
        }
        _ => {}
    }
}

/// Hand over what nothing is ahead of any more. Called between two frames, so a post that
/// left the queue has landed.
pub(crate) fn release<'a>(budget: &'a mut FrameBudget, event_tx: &'a mpsc::Sender<NetworkEvent>, mut hands: Hands<'a>) -> BoxedStep<'a> {
    let FrameBudget { early, limiter, .. } = budget;
    let (states, local) = (hands.server_states, hands.local_master);
    let due = early.due(limiter.hold(), |c| standing(c, states, local).is_some());
    Box::pin(async move {
        for change in due {
            hand_over(change, event_tx, &mut hands).await;
        }
    })
}

/// `early`, its author's changes, right behind the post whose own events wait in `post`. One
/// deleted meanwhile reaches Dart as a post it need not tell anybody about.
pub(crate) fn land<'a>(
    early: Vec<EarlyChange>,
    mut post: mpsc::Receiver<NetworkEvent>,
    event_tx: &'a mpsc::Sender<NetworkEvent>,
    mut hands: Hands<'a>,
) -> BoxedStep<'a> {
    Box::pin(async move {
        let mut events = Vec::new();
        while let Ok(event) = post.try_recv() {
            events.push(event);
        }
        // No handler sends more than two events a change.
        let (tx, mut rx) = mpsc::channel(2 * early.len() + 1);
        for change in early {
            hand_over(change, &tx, &mut hands).await;
        }
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        let deleted = events.iter().any(|e| matches!(e, NetworkEvent::ChannelMessageDeleted { .. }));
        for mut event in events {
            if deleted && let NetworkEvent::ChannelMessageReceived { duplicate, .. } = &mut event {
                *duplicate = true;
            }
            let _ = event_tx.send(event).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::operations::CrdtPayload;
    use crate::node::frame_hold::PeerFrame;
    use crate::node::resolver;
    use crate::storage::messages::RowV4;

    fn kp(n: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[n; 32])
    }

    fn change(master: &str, n: usize, weight: usize, behind: u64) -> EarlyChange {
        EarlyChange {
            sid: "s".into(),
            cid: "c".into(),
            mid: format!("{master}-{n}"),
            topic: "c".into(),
            device: master.into(),
            master: master.into(),
            sealed_ms: 1,
            behind,
            weight,
            envelope: MessageEnvelope::SessionAck,
        }
    }

    fn frame(from: &str) -> PeerFrame {
        PeerFrame { room: "s".into(), from: from.into(), topic: Some("c".into()), data: vec![1], direct: false }
    }

    fn mids(e: &EarlyChanges, of: &str) -> Vec<String> {
        e.waiting.iter().filter(|c| c.master == of).map(|c| c.mid.clone()).collect()
    }

    #[test]
    fn one_person_and_everybody_together_keep_so_much() {
        let mut e = EarlyChanges::default();
        e.push(change("light", 0, 1_000, 1));
        for n in 0..MAX_A_PERSON + 5 {
            e.push(change("many", n, 300, 1));
        }
        assert_eq!(mids(&e, "many"), (0..MAX_A_PERSON).map(|n| format!("many-{n}")).collect::<Vec<_>>(), "other than its newest went");
        for n in 0..100 {
            for who in ["big", "bigger"] {
                e.push(change(who, n, if who == "big" { 20_000 } else { 30_000 }, 1));
                let bytes: usize = e.waiting.iter().map(|c| c.weight).sum();
                assert!(bytes <= MAX_BYTES, "{bytes} bytes wait");
            }
        }
        assert_eq!((mids(&e, "light").len(), mids(&e, "many").len()), (1, MAX_A_PERSON), "a lighter person paid for the heaviest");
        assert!(!mids(&e, "big").is_empty() && mids(&e, "bigger")[0] == "bigger-0");
        e.push(change("whole", 0, MAX_BYTES + 1, 1));
        assert!(mids(&e, "whole").is_empty() && mids(&e, "light").len() == 1);
    }

    /// It waits for the frames that were there when it came, never for those that follow, and
    /// a few leave a look.
    #[test]
    fn a_change_waits_for_what_was_ahead_of_it() {
        let (mut hold, mut e) = (FrameHold::default(), EarlyChanges::default());
        hold.push(frame("p"), "p");
        hold.push(frame("q"), "q");
        let behind = hold.newest_of("s", "c").unwrap();
        for n in 0..A_LOOK + 1 {
            e.push(change("m", n, 300, behind));
        }
        hold.push(frame("p"), "p");
        assert!(e.due(&hold, |_| true).is_empty(), "a change passed a frame that was ahead of it");
        hold.pop("p");
        assert!(e.due(&hold, |_| true).is_empty(), "another device's frame may hold the post");
        hold.pop("q");
        let due: Vec<String> = e.due(&hold, |_| true).into_iter().map(|c| c.mid).collect();
        assert_eq!(due, (0..A_LOOK).map(|n| format!("m-{n}")).collect::<Vec<_>>(), "a flooder holds a change for as long as it posts");
        assert!(e.due(&hold, |c| c.master != "m").is_empty() && e.is_empty(), "one no longer allowed stays");
    }

    #[test]
    fn a_post_takes_its_authors_changes_only() {
        let mut e = EarlyChanges::default();
        let to = |who: &str, sid: &str| EarlyChange { sid: sid.into(), mid: "post".into(), ..change(who, 0, 300, 1) };
        for c in [to("author", "s"), to("other", "s"), to("author", "t"), change("author", 1, 300, 1)] {
            e.push(c);
        }
        let taken = e.take_of("s", "post", "author");
        assert_eq!(taken.iter().map(|c| (c.master.as_str(), c.sid.as_str())).collect::<Vec<_>>(), [("author", "s")]);
        assert_eq!(e.waiting.len(), 3);
    }

    /// A server, a member `m` and a bucket past its end, so that a topic frame waits.
    struct World {
        _tmp: crate::test_tmp::TestDir,
        path: String,
        pass: String,
        states: HashMap<String, ServerState>,
        budget: FrameBudget,
        shown: ShownCache,
        me: NativeKeypair,
        m: NativeKeypair,
    }

    const SID: &str = "srv-early";
    const CID: &str = "chan";

    impl World {
        fn new() -> Self {
            crate::crdt::set_identity_resolver(resolver::resolve);
            let tmp = crate::test_tmp::tempdir().unwrap();
            let path = tmp.path().join("m.db").to_string_lossy().to_string();
            let (me, m) = (kp(41), kp(42));
            drop(crate::storage::MessageStore::open(&path, &"ab".repeat(32)).unwrap());
            let state = message_ops::test_members_state(SID, &[CID, "quiet"], &[&me.peer_id(), &m.peer_id()]);
            Self {
                _tmp: tmp,
                path,
                pass: "ab".repeat(32),
                states: HashMap::from([(SID.to_string(), state)]),
                budget: FrameBudget::default(),
                shown: ShownCache::default(),
                me,
                m,
            }
        }

        /// The poster's bucket is spent and one more frame of its waits.
        fn post_waits(&mut self) {
            let topic = super::super::ring_auth::topic(&self.states[SID], CID);
            let now = std::time::Instant::now();
            let frame = PeerFrame { room: SID.into(), from: "poster".into(), topic: Some(topic), data: vec![1], direct: false };
            while self.budget.limiter.take(frame.clone(), now).is_some() {}
        }

        fn posts_gone(&mut self) {
            self.budget.limiter = Default::default();
        }

        fn put_row(&self) {
            crate::storage::MessageStore::open(&self.path, &self.pass)
                .unwrap()
                .insert_channel_message(SID, CID, &self.me.peer_id(), "hello", true, 1_000, None, None, Some("p1"), None, None, Some(1_000_000), None, RowV4::NONE)
                .unwrap();
        }

        fn op(&mut self, payload: CrdtPayload) {
            let state = self.states.get_mut(SID).unwrap();
            let op = state.create_op(payload);
            state.apply_op(&op).unwrap();
        }

        /// `m`'s reaction to `p1` in `cid`, dated `ts`.
        fn reaction(&self, cid: &str, ts: i64) -> MessageEnvelope {
            use base64::Engine as _;
            let pk = base64::engine::general_purpose::STANDARD.encode(self.m.public_key_protobuf());
            let (sig, pk) = super::super::crypto_handler::sign_message(&self.m, &pk, &format!("reaction:p1:+1:{ts}"));
            MessageEnvelope::AddReaction { mid: "p1".into(), emoji: "+1".into(), ts, sig, pk, sid: Some(SID.into()), cid: Some(cid.into()), dev: None }
        }

        fn keeps(&mut self, envelope: &MessageEnvelope, sealed_ms: i64) -> bool {
            let m = self.m.peer_id();
            let from = Sender { device: &m, master: &m };
            keep(&mut self.budget, envelope, 300, from, sealed_ms, &self.states, &self.shown, &self.me.peer_id(), &self.path, &self.pass)
        }

        /// One look; how many reactions landed.
        async fn landed(&mut self) -> usize {
            let (tx, mut rx) = mpsc::channel(16);
            let me = self.me.peer_id();
            let hands = Hands { keypair: &self.me, server_states: &self.states, shown: &mut self.shown, local_master: &me, db_path: &self.path, db_passphrase: &self.pass };
            release(&mut self.budget, &tx, hands).await;
            let mut n = 0;
            while let Ok(event) = rx.try_recv() {
                n += usize::from(matches!(event, NetworkEvent::ChannelReactionAdded { .. }));
            }
            n
        }
    }

    fn mute(m: &str) -> CrdtPayload {
        CrdtPayload::MemberMuted { peer_id: m.into(), expires_at: u64::MAX }
    }

    /// Only a change that would stand but for its missing row waits, and only while that row
    /// may still be among the waiting frames.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_change_waits_only_for_a_post_that_may_come() {
        let _g = resolver::test_lock();
        let now = super::super::types::now_ms();
        let mut w = World::new();
        let r = w.reaction(CID, now);
        assert!(!w.keeps(&r, now), "it waits though nothing does");
        w.post_waits();
        let elsewhere = w.reaction("quiet", now);
        assert!(!w.keeps(&elsewhere, now), "it waits for another channel's frames");
        assert!(!w.keeps(&MessageEnvelope::SessionAck, now));
        assert!(w.keeps(&r, now));
        w.put_row();
        assert!(!w.keeps(&r, now), "a change to a post we hold waits");
        assert_eq!(w.landed().await, 0, "it went before the frames ahead of it");
        w.posts_gone();
        assert_eq!(w.landed().await, 1, "a change that waited was thrown away");
        assert!(w.budget.early.is_empty());
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_change_to_a_malformed_id_never_waits() {
        let _g = resolver::test_lock();
        let now = super::super::types::now_ms();
        let mut w = World::new();
        w.post_waits();
        let to = |id: String| MessageEnvelope::DeleteMessage { mid: id, ts: now, sig: None, pk: None, sid: Some(SID.into()), cid: Some(CID.into()), dev: None };
        for bad in [String::new(), "p 1".into(), "p1\n".into(), "a".repeat(65)] {
            assert!(!w.keeps(&to(bad.clone()), now), "a change to {bad:?} waits");
        }
        assert!(w.budget.early.is_empty() && w.keeps(&to("a".repeat(64)), now));
    }

    /// Refused when it came = refused for good, whatever is allowed by its turn.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_change_refused_at_its_own_time_never_waits_for_a_better_one() {
        let _g = resolver::test_lock();
        let now = super::super::types::now_ms();
        let mut w = World::new();
        let m = w.m.peer_id();
        w.post_waits();
        w.op(mute(&m));
        let r = w.reaction(CID, now);
        assert!(!w.keeps(&r, now), "a muted member's reaction waits for the end of its mute");
        let back = MessageEnvelope::RemoveReaction { mid: "p1".into(), emoji: "+1".into(), ts: now, sig: None, pk: None, sid: Some(SID.into()), cid: Some(CID.into()), dev: None };
        assert!(w.keeps(&back, now), "a mute stops nobody from taking something back");
        w.op(CrdtPayload::MemberRemoved { peer_id: m.clone(), seen: None });
        assert!(!w.keeps(&back, now), "a stranger's change takes up room");
    }

    /// Muted or removed while it waits: it is gone at the next look, though the frames ahead
    /// of it still wait and the mute ends before its turn.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_change_goes_with_its_senders_right_to_it() {
        let _g = resolver::test_lock();
        let now = super::super::types::now_ms();
        for removed in [false, true] {
            let mut w = World::new();
            let m = w.m.peer_id();
            w.put_row();
            w.post_waits();
            let r = MessageEnvelope::AddReaction { mid: "p2".into(), emoji: "+1".into(), ts: now, sig: None, pk: None, sid: Some(SID.into()), cid: Some(CID.into()), dev: None };
            assert!(w.keeps(&r, now));
            w.op(if removed { CrdtPayload::MemberRemoved { peer_id: m.clone(), seen: None } } else { mute(&m) });
            assert_eq!(w.landed().await, 0);
            assert!(w.budget.early.is_empty(), "removed {removed}: it still waits");
        }
        // Its device is taken off its person's roster.
        let mut w = World::new();
        let m = w.m.peer_id();
        w.post_waits();
        let r = w.reaction(CID, now);
        assert!(w.keeps(&r, now));
        resolver::mark_revoked(std::slice::from_ref(&m));
        assert_eq!(w.landed().await, 0);
        resolver::unmark_revoked(std::slice::from_ref(&m));
        assert!(w.budget.early.is_empty(), "a removed device's change still waits");
    }

    /// The date it carries is held to when its frame was sealed, not to when its turn came.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_change_is_dated_by_its_own_frame() {
        let _g = resolver::test_lock();
        let now = super::super::types::now_ms();
        let skew = super::super::crypto_handler::MAX_FUTURE_SKEW_MS;
        for (sealed, lands) in [(now - 2 * skew, 0), (now, 1)] {
            let mut w = World::new();
            w.post_waits();
            let r = w.reaction(CID, now);
            assert!(w.keeps(&r, sealed));
            w.put_row();
            w.posts_gone();
            assert_eq!(w.landed().await, lands, "sealed {} ms before its date", now - sealed);
        }
    }
}
