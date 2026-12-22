//! A member's verdict on a join ask, and what an ask may leave behind (HOL-SEC-192).
//!
//! Anyone holding an invite link can seal an ask, and identities are free, so an ask
//! keeps its asker's roster and card only when the server would admit it. Both the answer
//! and that bound read [`verdict`], so they never part.

use crate::crdt::operations::{JoinAsk, MemberRole};
use crate::crdt::server_state::{AdmissionRefusal, ServerState};

use super::twitch::{self, TwitchServerSettings};

/// The owner's notices (`NetworkEvent::JoinsWaiting`, `CheckpointTooLarge`) at most once
/// a day per server: the last time each was shown, bounded since a stranger's asks
/// reach the answer path (oldest first out).
static NOTICES: std::sync::Mutex<Vec<(&'static str, String, u64)>> = std::sync::Mutex::new(Vec::new());
const NOTICE_EVERY_MS: u64 = 24 * 3600 * 1000;
const MAX_NOTICES: usize = 256;

/// Whether the owner's `kind` notice for `server_id` is due at `now_ms`; marks it shown.
pub(crate) fn owner_notice_due(kind: &'static str, server_id: &str, now_ms: u64) -> bool {
    let mut seen = NOTICES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(i) = seen.iter().position(|(k, s, _)| *k == kind && s == server_id) {
        if now_ms.saturating_sub(seen[i].2) < NOTICE_EVERY_MS {
            return false;
        }
        seen.remove(i);
    }
    if seen.len() >= MAX_NOTICES {
        seen.remove(0);
    }
    seen.push((kind, server_id.to_string(), now_ms));
    true
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Admit,
    /// `settles` records the ask as answered; an interactive refusal (a Twitch
    /// credential or adult-content consent still to come) leaves it open.
    Refuse { reason: String, settles: bool },
    /// Only someone above us admits this ask and is online to: the owner on an
    /// owner-verified server, staff past the span cap. We answer nothing; the joiner's
    /// retry inside `JOIN_SERVE_RETRY_WINDOW` reaches them past the coordinator gate.
    StaffsCall,
    /// HOL-SEC-235: the ask names a key set no later than the owner's newest cut, which a
    /// device cut off then may hold (`ServerState::join_key_waits`). Nothing is answered
    /// and nothing records it as answered: the ask is judged again once a new key is set.
    Later,
    /// HOL-SEC-264: the only rule the admission would meet is the day's pace of brand-new
    /// identities. Nothing is answered, kept or recorded: the joiner asks again later.
    Wait,
}

/// The refusal an ask made with a link the owner reset gets.
pub(crate) const INVITE_RESET: &str = "invite_reset";

tokio::task_local! {
    /// Set while a join box that a key an invite reset retired opened is handled.
    pub(crate) static OLD_LINK: bool;
}

/// Whether the join request being handled came in a box a retired invite key opened.
pub(crate) fn old_link() -> bool {
    OLD_LINK.try_with(|old| *old).unwrap_or(false)
}

/// Why a newcomer's ask was not made with the server's current invite link, if it was
/// not: a retired key opened its box or its signed key names one, or it names no key
/// (an older client). During an owner's recovery a key set by the device it cut off
/// counts as reset already (F5): that device would admit whom it likes until the settling.
pub(crate) fn link_refusal(state: &ServerState, ask: Option<&JoinAsk>, old_link: bool) -> Option<&'static str> {
    if old_link || state.join_key_dropped(&state.authority) {
        return Some(INVITE_RESET);
    }
    match ask.and_then(|a| a.key.as_ref()) {
        None => Some(super::sync_handler::INVITE_OUTDATED),
        Some(key) if state.join_public_text().as_ref() != Some(key) => Some(INVITE_RESET),
        Some(_) => None,
    }
}

/// The gates a joiner meets, in the order the joiner is told: a reset link, ban,
/// private, full, Twitch, owner-verify, adult-content consent. Our own devices skip
/// them; a reset link, private and full never refuse a returning member. The 18+
/// consent does: it belongs to the joining device, which may have lost the server.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verdict(
    state: &ServerState,
    member_master: &str,
    is_sibling: bool,
    already_member: bool,
    ask: Option<&JoinAsk>,
    old_link: bool,
    twitch_proof_json: Option<&str>,
    nsfw_confirmed: bool,
    local_master: &str,
    reachable: impl Fn(&str) -> bool,
) -> Verdict {
    let refuse = |reason: String, settles: bool| Verdict::Refuse { reason, settles };
    if is_sibling {
        return Verdict::Admit;
    }
    // First, so an old link learns nothing else of the server (its name, its gates).
    if !already_member && let Some(reason) = link_refusal(state, ask, old_link) {
        return refuse(reason.into(), true);
    }
    // Read only once the link is the current one (HOL-SEC-235).
    if !already_member && state.join_key_waits() {
        return Verdict::Later;
    }
    if state.is_banned(member_master) {
        return refuse("banned".into(), true);
    }
    // The joiner gave this ask up: whatever the ring still holds of it admits nobody.
    if !already_member && ask.is_some_and(|a| state.ask_withdrawn(member_master, a.at)) {
        return refuse(super::sync_handler::JOIN_WITHDRAWN.into(), true);
    }
    if !already_member && state.is_private() {
        return refuse(format!("server_private:{}", state.name()), true);
    }
    if !already_member && super::member_cap::is_full(state) {
        return refuse(format!("server_full:{}:{}", state.name(), super::member_cap::effective_cap(state)), true);
    }
    if let Some(tw) = TwitchServerSettings::from_server_state(state) {
        let failed = match twitch_proof_json {
            None => Some("twitch_required".to_string()),
            Some(entry) => twitch::validate_follow_credential(entry, member_master, &tw).err(),
        };
        if let Some(reason) = failed {
            // The joiner's client shows the requirements and retries with a credential.
            return if reason == "twitch_required" {
                refuse(
                    format!(
                        "twitch_required:{}:{}:{}:{}:{}",
                        tw.channel_id, tw.channel_name, state.name(), tw.min_follow_days, tw.require_sub,
                    ),
                    false,
                )
            } else {
                refuse(format!("twitch_failed:{}:{}:{}", tw.channel_name, state.name(), reason), true)
            };
        }
        let owner = state.roles.iter().find(|(_, reg)| *reg.read() == MemberRole::Owner).map(|(id, _)| id.as_str());
        if tw.owner_verify && let Some(owner) = owner && owner != local_master {
            return if reachable(owner) {
                Verdict::StaffsCall
            } else {
                refuse(format!("twitch_owner_offline:{}", state.name()), true)
            };
        }
    }
    if state.is_nsfw() && !nsfw_confirmed {
        return refuse(format!("nsfw_confirm:{}", state.name()), false);
    }
    // Last, so every refusal a joiner can act on is told first. Past the span cap only a
    // moderator or the owner admits: anyone else steps aside for staff online, or with
    // none online tells the joiner and leaves the ask open for staff. The pace clears
    // within the day, so its joiner waits unanswered.
    if !already_member {
        match answered_refusal(state, member_master, ask, twitch_proof_json) {
            Some(AdmissionRefusal::Spans) if !staff(state, local_master) => {
                let staff_online = state.members.keys().any(|m| m != member_master && staff(state, m) && reachable(m));
                return if staff_online { Verdict::StaffsCall } else { refuse(REJOIN_LIMIT.into(), false) };
            }
            Some(AdmissionRefusal::Pace) => return Verdict::Wait,
            _ => {}
        }
    }
    Verdict::Admit
}

/// HOL-SEC-234's hold, a newcomer's side: whether our owner device, still restoring the
/// server, writes its own admission of `member_master`, whom our fold already seats, on
/// `ask`. A newcomer's fold seats no member until the settling (its only base is a cut-off
/// device's checkpoint), so a kept member's admission of it never folds there. Only for a
/// seat opened after the owner's newest cut (a seat from before stands everywhere), only
/// on an ask the newcomer gate would take now ([`verdict`] skips it for a member), and
/// once per seat.
pub(crate) fn owner_reseats(state: &ServerState, member_master: &str, ask: Option<&JoinAsk>, old_link: bool, local_master: &str) -> bool {
    let Some(ask) = ask.filter(|a| a.verifies(&state.server_id, member_master)) else { return false };
    let Some(cut) = state.owner_cut_ms() else { return false };
    let spans = crate::crdt::members::derive(&state.events_of(member_master));
    let Some(seat) = spans.last().filter(|s| s.until_ms == u64::MAX) else { return false };
    member_master != local_master
        && state.current_owner().as_deref() == Some(local_master)
        && seat.from_ms > cut
        && !seat.admitted.iter().any(|(by, _)| by == local_master)
        && link_refusal(state, Some(ask), old_link).is_none()
        && !state.join_key_waits()
        && !state.ask_withdrawn(member_master, ask.at)
}

/// The refusal a non-staff answerer gives an identity that holds `MAX_SPANS_PER_IDENTITY`
/// spans (HOL-SEC-264); a moderator or the owner still admits it.
pub(crate) const REJOIN_LIMIT: &str = "rejoin_limit";

/// A moderator, an admin or the owner, as the fold reads our identity's role.
fn staff(state: &ServerState, local_master: &str) -> bool {
    state.is_member(local_master) && matches!(state.get_role(local_master), MemberRole::Owner | MemberRole::Admin | MemberRole::Moderator)
}

/// The display name an admission carries: the joiner's short id.
pub(crate) fn admission_name(master: &str) -> String {
    format!("{}...{}", &master[..4.min(master.len())], &master[master.len().saturating_sub(4)..])
}

/// What the admission we would author now meets of every rule, the span cap and the pace
/// included (the rules an answerer judges for the fold).
fn answered_refusal(state: &ServerState, master: &str, ask: Option<&JoinAsk>, twitch_proof_json: Option<&str>) -> Option<AdmissionRefusal> {
    let payload = crate::crdt::operations::CrdtPayload::MemberAdded {
        peer_id: master.to_string(),
        display_name: admission_name(master),
        follow: TwitchServerSettings::from_server_state(state).and(twitch_proof_json.map(str::to_string)),
        ask: ask.cloned(),
    };
    state.admission_probe(payload).and_then(|op| state.admission_refusal_answering(&op))
}

/// Whether an ask may keep its asker's roster and card: only one the server would admit,
/// which the member cap bounds, and for a newcomer only on its own signed ask, as the
/// admission itself needs. A banned asker's own signed ask keeps too, so the members see
/// who was refused: the ban list, never the asker, bounds those.
pub(crate) fn may_keep(
    verdict: &Verdict,
    server_id: &str,
    member_master: &str,
    already_member: bool,
    banned: bool,
    ask: Option<&JoinAsk>,
) -> bool {
    let signed = ask.is_some_and(|a| a.verifies(server_id, member_master));
    (matches!(verdict, Verdict::Admit | Verdict::StaffsCall) && (already_member || signed)) || (banned && signed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Invite reset: a newcomer's request is refused for its link before any gate that
    /// names the server, whatever the box held: one a retired key opened as reset, one
    /// naming no key as outdated.
    #[test]
    fn the_link_gate_comes_first_whatever_the_box_held() {
        let (mut s, _) = crate::crdt::testkeys::owned_state("s1", "Secret name", 1);
        let set = |s: &mut ServerState, b: u8| {
            let op = s.create_op(crate::crdt::operations::CrdtPayload::JoinKeySet {
                secret: crate::crdt::operations::JoinSecret(hex::encode([b; 32])),
            });
            let _ = s.apply_op(&op);
        };
        set(&mut s, 1);
        set(&mut s, 2);
        let op = s.create_op(crate::crdt::operations::CrdtPayload::ServerSettingChanged { key: "is_private".into(), value: "true".into() });
        let _ = s.apply_op(&op);
        let joiner = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[50; 32]);
        let key = |b: u8| super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&[b; 32]));
        let judge = |ask: Option<&JoinAsk>, old: bool| verdict(&s, &joiner.peer_id(), false, false, ask, old, None, false, "owner", |_| false);
        let refused = |reason: &str| Verdict::Refuse { reason: reason.into(), settles: true };

        assert_eq!(judge(None, true), refused(INVITE_RESET), "no ask, in a box a retired key opened");
        let keyless = JoinAsk::sign("s1", 1, &joiner);
        assert_eq!(judge(Some(&keyless), true), refused(INVITE_RESET), "a keyless ask a retired key opened");
        assert_eq!(judge(None, false), refused(super::super::sync_handler::INVITE_OUTDATED), "no ask names no key");
        assert_eq!(judge(Some(&keyless), false), refused(super::super::sync_handler::INVITE_OUTDATED));
        let old = JoinAsk::sign_for_invite("s1", 1, &key(1), &joiner).unwrap();
        assert_eq!(judge(Some(&old), false), refused(INVITE_RESET));
        let current = JoinAsk::sign_for_invite("s1", 1, &key(2), &joiner).unwrap();
        assert_eq!(judge(Some(&current), false), refused("server_private:Secret name"), "the current link meets the gates");
        assert_eq!(
            verdict(&s, &joiner.peer_id(), false, true, None, true, None, false, "owner", |_| false),
            Verdict::Admit,
            "a returning member is no newcomer",
        );
    }

    /// F5: while part A's hold keeps the cut-off device's `JoinKeySet` counting, an ask
    /// naming that key is refused as reset (that device would admit whom it likes until the
    /// settling); a returning member is still no newcomer, and before the recovery the same
    /// ask meets the gates.
    #[test]
    fn a_key_the_cut_off_device_set_admits_nobody_new_during_the_hold() {
        use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, MEMBER, MEMBER_PHONE};
        let (mut owner, mut log) = baseless_world();
        let secret = [5u8; 32];
        log.push(owner.author_checked(crate::crdt::operations::CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode(secret)) }).unwrap());
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let joiner = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[52; 32]);
        let key = super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&secret));
        let ask = JoinAsk::sign_for_invite(&m.server_id, 1, &key, &joiner).unwrap();
        let judge = |s: &ServerState, member: bool| verdict(s, &joiner.peer_id(), false, member, Some(&ask), false, None, false, "member", |_| false);
        assert_eq!(m.join_public_text(), Some(key.clone()), "precondition: the owner's phone set the key in force");
        assert!(!m.join_key_dropped(&m.authority));
        assert_eq!(judge(&m, false), Verdict::Admit, "control: before the recovery the link admits");
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.in_recovery() && m.join_public_text() == Some(key.clone()), "precondition: part A keeps the phone's key");
        assert!(m.join_key_dropped(&m.authority));
        assert_eq!(judge(&m, false), Verdict::Refuse { reason: INVITE_RESET.into(), settles: true }, "the cut-off device's key admitted a newcomer");
        assert_eq!(judge(&m, true), Verdict::Admit, "a returning member was refused");
    }

    /// HOL-SEC-235: a newcomer naming a key set no later than the owner's newest cut is
    /// left unanswered, with nothing recorded and nothing of the ask kept; an old link is
    /// still refused as reset first, a returning member is no newcomer, and a key set
    /// after the cut admits.
    #[test]
    fn a_key_from_before_the_owners_cut_leaves_a_newcomer_unanswered() {
        let (mut s, owner) = crate::crdt::testkeys::owned_state("s1", "Open", 1);
        let set = |s: &mut ServerState, b: u8| {
            let op = s.create_op(crate::crdt::operations::CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode([b; 32])) });
            let _ = s.apply_op(&op);
            op.hlc.physical_ms
        };
        set(&mut s, 1);
        let cut = set(&mut s, 2);
        s.cut = true;
        let mut view = crate::crdt::authority::AuthorityView::judging();
        let auth = crate::identity::roster::Authority { cut_ms: Some(cut as i64), ..Default::default() };
        view.insert(owner, crate::crdt::authority::ViewEntry { key: Some("k".into()), auth: Some(auth) });
        s.authority = std::sync::Arc::new(view);
        let joiner = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[53; 32]);
        let key = |b: u8| super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&[b; 32]));
        let current = JoinAsk::sign_for_invite("s1", 1, &key(2), &joiner).unwrap();
        let old = JoinAsk::sign_for_invite("s1", 1, &key(1), &joiner).unwrap();
        let judge = |s: &ServerState, ask: &JoinAsk, member: bool| verdict(s, &joiner.peer_id(), false, member, Some(ask), false, None, false, "owner", |_| false);
        assert_eq!(judge(&s, &current, false), Verdict::Later, "a key set at the owner's cut admitted a newcomer");
        assert_eq!(judge(&s, &old, false), Verdict::Refuse { reason: INVITE_RESET.into(), settles: true }, "an old link is refused first");
        assert_eq!(judge(&s, &current, true), Verdict::Admit, "a returning member is no newcomer");
        let keeps = |v: &Verdict| may_keep(v, "s1", &joiner.peer_id(), false, false, Some(&current));
        assert!(keeps(&Verdict::Admit) && !keeps(&Verdict::Later), "an ask left unanswered keeps nothing");
        while crate::crdt::hlc::wall_clock_ms() <= cut {
            std::thread::yield_now();
        }
        set(&mut s, 3);
        let fresh = JoinAsk::sign_for_invite("s1", 1, &key(3), &joiner).unwrap();
        assert_eq!(judge(&s, &fresh, false), Verdict::Admit, "a key set after the cut admits");
    }

    /// x2-flaky F1: during the owner's restore its device writes its own admission of a
    /// seated member only for a seat someone else opened after the owner's cut, on an ask
    /// the newcomer gate would take now (current link, a key set after the cut, not
    /// withdrawn), and once per seat. MEMBER's replica under part A's hold is the fold.
    #[test]
    fn x2_the_owner_reseats_only_a_newcomer_of_the_hold_on_an_ask_the_gate_takes() {
        use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, LAPTOP, MEMBER, MEMBER_OLD, MEMBER_PHONE, MOD, MOD_PHONE, NEWCOMER, OWNER};
        use crate::crdt::operations::{CrdtPayload as P, JoinSecret};
        use crate::crdt::testkeys::keys;
        let key = |b: u8| super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&[b; 32]));
        let set_key = |s: &mut ServerState, b: u8| s.author_checked(P::JoinKeySet { secret: JoinSecret(hex::encode([b; 32])) }).expect("the laptop sets a key");
        let admit = |s: &mut ServerState, who: u8, ask: &JoinAsk| {
            s.author_checked(P::MemberAdded { peer_id: keys(who).1, display_name: "m".into(), follow: None, ask: Some(ask.clone()) }).expect("an admission")
        };
        let pass = |ms: u64| {
            while crate::crdt::hlc::wall_clock_ms() <= ms {
                std::thread::yield_now();
            }
        };
        let (_, mut log) = baseless_world();
        // Before the cut: the owner's counted laptop sets key 6, MOD admits MEMBER_OLD on it.
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        log.push(set_key(&mut laptop, 6));
        let mut moderator = baseless_replica(&log, MOD, MOD_PHONE, true);
        let sid = moderator.server_id.clone();
        let ask_at = |who: u8, b: u8| JoinAsk::sign_for_invite(&sid, crate::crdt::hlc::wall_clock_ms() as i64, &key(b), &keys(who).0).unwrap();
        log.push(admit(&mut moderator, MEMBER_OLD, &ask_at(MEMBER_OLD, 6)));
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        let cut = m.recovery.as_ref().and_then(|r| r.owner_at).expect("the owner's cut");
        assert!(m.in_recovery() && m.owner_cut_ms().is_some(), "precondition: part A holds");
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let reseats = |s: &ServerState, who: u8, ask: &JoinAsk, old: bool, local: &str| owner_reseats(s, &keys(who).1, Some(ask), old, local);
        pass(cut);

        // A key in force at the cut (HOL-SEC-235): its newcomer is not re-seated.
        let on_6 = ask_at(NEWCOMER, 6);
        admit(&mut m, NEWCOMER, &on_6);
        assert!(m.is_member(&keys(NEWCOMER).1) && m.join_public_text() == Some(key(6)) && !m.join_key_dropped(&m.authority), "precondition");
        assert!(m.join_key_waits(), "precondition: the key waits");
        assert!(!reseats(&m, NEWCOMER, &on_6, false, &owner), "a seat on a key in force at the cut");

        // The laptop sets key 7 after the cut; a kept member admits a newcomer on it.
        laptop.authority = view_after(false);
        let _ = laptop.rebuild_now();
        let k7 = set_key(&mut laptop, 7);
        m.ingest_remote(std::slice::from_ref(&k7));
        assert!(m.join_public_text() == Some(key(7)) && !m.join_key_waits(), "precondition: key 7 admits");
        const N2: u8 = 40;
        let on_7 = ask_at(N2, 7);
        admit(&mut m, N2, &on_7);
        assert!(reseats(&m, N2, &on_7, false, &owner), "control: the hold's newcomer is re-seated");
        assert!(!reseats(&m, N2, &on_7, true, &owner), "an ask a retired key's box held");
        assert!(!reseats(&m, N2, &ask_at(N2, 6), false, &owner), "an ask naming the old link");
        let forged = JoinAsk::sign_for_invite(&sid, on_7.at, &key(7), &keys(41).0).unwrap();
        assert!(!reseats(&m, N2, &forged, false, &owner), "an ask another identity signed");
        assert!(!reseats(&m, N2, &on_7, false, &keys(MOD).1), "a device of an identity that does not own the server");
        assert!(!reseats(&m, N2, &on_7, false, &member), "the admitter itself");
        assert!(m.is_member(&keys(MEMBER_OLD).1), "precondition: MEMBER_OLD keeps its seat");
        assert!(!reseats(&m, MEMBER_OLD, &ask_at(MEMBER_OLD, 7), false, &owner), "a seat opened before the cut");

        // No fold holds a seat whose ask was withdrawn (a withdrawal folds only for a
        // non-member and voids the asks it covers), so the stamp is set by hand.
        let mut withdrawn = m.clone();
        let at = withdrawn.op_log.last().map(|o| o.hlc.clone()).expect("an op");
        withdrawn.stamps.withdraw(&keys(N2).1, on_7.at, &at, &owner);
        assert!(withdrawn.is_member(&keys(N2).1) && withdrawn.ask_withdrawn(&keys(N2).1, on_7.at), "precondition: withdrawn, still seated");
        assert!(!reseats(&withdrawn, N2, &on_7, false, &owner), "a withdrawn ask");

        // Once per seat: an admission of ours in it already, even on a newer ask.
        let mut ours = m.clone();
        ours.ingest_remote(&[admit(&mut laptop, N2, &on_7)]);
        let seat = crate::crdt::members::derive(&ours.events_of(&keys(N2).1)).pop().expect("a seat");
        assert!(seat.admitted.iter().any(|(by, _)| *by == owner), "precondition: our admission in the seat");
        assert!(!reseats(&ours, N2, &ask_at(N2, 7), false, &owner), "a second admission of ours");
    }

    /// A member whose device lost the server (a reset, a fresh install) is asked the
    /// 18+ question again: the consent belongs to the device that joins, and only our
    /// own devices skip it.
    #[test]
    fn w4_iospush_a_returning_member_is_asked_the_18_plus_question_again() {
        let (mut s, _) = crate::crdt::testkeys::owned_state("s1", "Adult", 1);
        let op = s.create_op(crate::crdt::operations::CrdtPayload::ServerSettingChanged { key: "is_nsfw".into(), value: "true".into() });
        let _ = s.apply_op(&op);
        let joiner = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[51; 32]);
        let judge = |sibling: bool, member: bool, confirmed: bool| {
            verdict(&s, &joiner.peer_id(), sibling, member, None, false, None, confirmed, "owner", |_| false)
        };
        let ask = Verdict::Refuse { reason: "nsfw_confirm:Adult".into(), settles: false };
        assert_eq!(judge(false, true, false), ask, "a returning member");
        assert_eq!(judge(false, true, true), Verdict::Admit, "a returning member who confirmed");
        assert_eq!(judge(true, true, false), Verdict::Admit, "our own device");
    }

    /// tmp7-8: a newcomer's ask its joiner withdrew is refused for good, before any gate
    /// naming the server; a newer ask of the same joiner and a member asking again are not.
    #[test]
    fn a_withdrawn_ask_is_refused_and_settles() {
        use crate::crdt::operations::{CrdtPayload, JoinWithdrawal};
        let (mut s, _) = crate::crdt::testkeys::owned_state("s1", "S", 1);
        let op = s.create_op(CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode([5u8; 32])) });
        let _ = s.apply_op(&op);
        let key = super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&[5; 32]));
        let joiner = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[53; 32]);
        let ask = |at: i64| JoinAsk::sign_for_invite("s1", at, &key, &joiner).unwrap();
        let judge = |s: &ServerState, at: i64, member: bool| verdict(s, &joiner.peer_id(), false, member, Some(&ask(at)), false, None, false, "owner", |_| false);
        assert_eq!(judge(&s, 10, false), Verdict::Admit, "precondition: the ask admits");
        let op = s.create_op(CrdtPayload::JoinWithdrawn {
            joiner: joiner.peer_id(),
            withdrawal: Box::new(JoinWithdrawal::sign("s1", 10, &key, &joiner).unwrap()),
        });
        let _ = s.apply_op(&op);
        let refused = Verdict::Refuse { reason: super::super::sync_handler::JOIN_WITHDRAWN.into(), settles: true };
        assert_eq!(judge(&s, 10, false), refused, "the withdrawn ask");
        assert_eq!(judge(&s, 9, false), refused, "an older ask the withdrawal covers");
        assert_eq!(judge(&s, 11, false), Verdict::Admit, "a newer ask of the same joiner");
        assert_eq!(judge(&s, 10, true), Verdict::Admit, "a member asking again");
    }
}

/// A Wait keeps nothing whoever asks: a banned asker is refused before the pace, so the
/// one `may_keep` clause that ignores the verdict never meets a Wait (HOL-SEC-264). The
/// join arm stashes only what `may_keep` keeps, so it needs no Wait filter of its own.
#[cfg(test)]
mod wait_tests {
    use super::*;

    #[test]
    fn a_wait_keeps_nothing_and_a_banned_asker_never_waits() {
        use crate::crdt::operations::{CrdtPayload, JoinSecret};
        use crate::identity::native_identity::NativeKeypair;
        let (mut s, _) = crate::crdt::testkeys::owned_state("s1", "S", 1);
        let op = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret(hex::encode([5u8; 32])) });
        s.apply_op(&op).unwrap();
        let key = super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&[5; 32]));
        let (banned, other) = (NativeKeypair::from_secret_bytes(&[54; 32]), NativeKeypair::from_secret_bytes(&[55; 32]));
        let ask = |who: &NativeKeypair| JoinAsk::sign_for_invite("s1", crate::crdt::hlc::wall_clock_ms() as i64, &key, who).unwrap();
        for member in [false, true] {
            for asked in [None, Some(&ask(&banned))] {
                assert!(!may_keep(&Verdict::Wait, "s1", &banned.peer_id(), member, false, asked), "member {member}, signed {}", asked.is_some());
            }
        }
        let op = s.create_op(CrdtPayload::MemberBanned { peer_id: banned.peer_id(), seen: None });
        s.apply_op(&op).unwrap();
        let _switches = crate::crdt::limits::test_switches();
        crate::crdt::limits::set_pace_for_test(Some(1));
        let judge = |who: &NativeKeypair| verdict(&s, &who.peer_id(), false, false, Some(&ask(who)), false, None, false, "owner", |_| false);
        assert_eq!(judge(&other), Verdict::Wait, "precondition: the day's room is taken");
        assert_eq!(judge(&banned), Verdict::Refuse { reason: "banned".into(), settles: true });
    }
}

#[cfg(test)]
mod notice_tests {
    #[test]
    fn an_owner_notice_shows_once_a_day_per_server_and_kind() {
        let day = super::NOTICE_EVERY_MS;
        assert!(super::owner_notice_due("joins_waiting", "s1", 1_000));
        assert!(!super::owner_notice_due("joins_waiting", "s1", 1_000 + day - 1), "not twice a day");
        assert!(super::owner_notice_due("checkpoint_too_large", "s1", 1_000), "each kind on its own");
        assert!(super::owner_notice_due("joins_waiting", "s2", 1_000), "each server on its own");
        assert!(super::owner_notice_due("joins_waiting", "s1", 1_000 + day), "again a day on");
        for i in 0..super::MAX_NOTICES + 10 {
            super::owner_notice_due("joins_waiting", &format!("x{i}"), 5_000);
        }
        assert!(super::NOTICES.lock().unwrap().len() <= super::MAX_NOTICES, "bounded");
    }
}
