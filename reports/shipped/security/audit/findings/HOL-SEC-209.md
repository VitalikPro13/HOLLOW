# HOL-SEC-209: A leader's catch-up responder could take the leader's KeyPackage unasked

```
ID:          HOL-SEC-209                 Status: Fixed after 0.14.1
                                          (track a15-leader, local, not released;
                                          residual: a request without the optional
                                          statement, from 0.14 or a modified client,
                                          is judged by the 120 s window alone)
Severity:    Low                         (Impact L: the leader, and through the fork rule
                                          every member that probes it, can be moved onto a
                                          copy of the group the requester made, which costs
                                          repairs and new media keys but reveals nothing the
                                          member could not already read; Exploitability L:
                                          needs a member with a modified client that ranks
                                          next to the leader by standing)
Category:    Authorization
Component:   rust/hollow_core/src/node/swarm.rs (the MlsKeyPackageRequest arm),
             rust/hollow_core/src/node/crypto_handler.rs (may_repair_our_leaf,
             may_repair_held_leaf, stated_copy_needs_our_repair, key_package_request),
             rust/hollow_core/src/node/standing.rs (LeadBook),
             rust/hollow_core/src/node/types.rs (MlsKeyPackageRequest.view, EpochView)
Boundary:    TB-2 (other members of a server)
Traces to:   CLAUDE.md "MLS stand-in authority = STANDING ... catch-up excludes the peer
             BEHIND"; wiki security_write_gates (the "Who may answer, repair or commit"
             row and the MlsKeyPackageRequest row); R-E2-11, R-E2-12
Attacker:    a member of the server with a modified client
Found:       2026-11-20 (track a15-leader, a test written for an observation in the
             track's handoff)
Affected:    0.14.0, 0.14.1
Fix commit:  not committed (a15-leader worktree)
Disclosure:  with the next release's notes
```

## Description

A device holding a leaf answers a KeyPackage request only from someone entitled to repair
that leaf (`may_repair_our_leaf`): the owner, the subgroup's coordinator, or the member
its own election names to answer its catch-up. That election leaves out the peer that is
behind, so for the leader itself it names the next member by standing. The gate asked only
WHO the requester was, never whether this device had turned to it, so the leader's
responder could ask for the leader's KeyPackage at any time, in a healthy group. Having
answered, the leader counts a Welcome from that member as one it asked for
(`asked_for_leaf`), and the member could seat it in a copy of the group it made. The fork
rule keeps the leader's copy, so members that probe the leader would then be repaired onto
it too.

## Fix

The KeyPackage request gate for a leaf we hold is `may_repair_held_leaf`: the owner and
the subgroup's coordinator as before, and our catch-up responder only within
`ASKED_WINDOW` (120 s) after this device invited that same master in that same group. An
invitation is stamped by every message with which a device turns to another for its
group: an epoch probe (`send_epoch_probe`), an epoch hint carried in a `SyncRequest`
(`note_carried_epoch_hint`, stamped where the node seals carried frames and, for the paced
asks every connect sends, which leave through the pacer and skip that stage, from the
(device, server) pair the pacer notes, which the event loop drains each turn
(`FrameBudget::take_epoch_hints`); an ask that waited in a pending queue stamps again when
a device's return or a new session releases it, as it may have waited past the window; the
first version of this fix missed paced asks, so a connect hint invited nobody), a fork-stay
deferral (`handle_epoch_hint`) and a repair ask (`ask_leaf_repair`,
`ask_repair_of_stale_leaves`, `repair_unbound_leaves`). The stamps
(`LeadBook::note_repair_invite`, keyed by group and master) live in RAM, are written only by
this device's own sends and are bounded (4,096, expired ones dropped first, then the
oldest). A restart clears them: until this device's first probe or sync hint of the new
run, which every connect sends, only the owner and the coordinator can repair its leaf.
`may_repair_our_leaf` itself is unchanged; the leafless subgroup path still uses it.

Routine traffic opens that window in a healthy group too: a voice join and the SFrame heal
steps probe the responder, and every connect's sync ask carries an epoch hint. So the
request also states the requester's copy of the group: `MlsKeyPackageRequest` gains an
optional `view` (`EpochView`: epoch, `epoch_auth` digest, standing bit, the fields of an
`MlsEpochProbe`; `#[serde(default)]`, skipped when absent), which every 0.15 requester
holding the group fills (`key_package_request`, `our_epoch_view`, at all four send sites:
the epoch-hint repair, the voice heal, subgroup reconcile and the connect-time
coordinator ask). Inside the window the responder clause then answers only when that copy
says ours needs the repair (`stated_copy_needs_our_repair`), judged as the requester's
`handle_epoch_hint` judged our probe: a later epoch than ours, or a digest that differs
from ours as we had it at the stated epoch, ours or an earlier one, where ours is not the
copy the fork rule keeps (`our_fork_stays`: across the gate flip the ON side's, else the
copy of the authority's acting device, which is ours only when our identity is the
authority and no lower device of ours is online). The copy that stays can be behind ours,
when our side moved on after the fork (more commits, a turn, a commit in flight), so an
earlier epoch is judged by our digest there, never refused for being earlier; the second
version of this fix refused it, and such a fork never healed between 0.15 peers. A copy
equal to ours, one behind it on our own lineage (our digest at that epoch), or one at an
epoch we no longer remember is refused however recent the invitation. A request without
`view` keeps the window rule.

The field is additive. 0.14.0 and 0.14.1 declare the variant with the same two fields and
no `deny_unknown_fields`, so serde drops `view`; the frame seal signs the body bytes as
sent (`frame_auth`), never a re-serialization; the request stays on the `Relay` lane and
its `live_only` class is unchanged, and the relay reads no more than an epoch probe already
shows it (an epoch and the digest of its authenticator).

## Test

Unit `a_responder_repairs_a_held_leaf_only_after_we_invited_it` (the responder refused
unasked, refused on an invitation of another master, in another group or past the window,
accepted within it; the owner and the coordinator need none). Unit
`a_stated_copy_decides_whether_our_responder_may_repair_a_held_leaf` (inside the window: no
statement answered, our own copy refused as a member and as the authority, a later epoch
answered, an earlier one refused on our lineage and answered on a fork whose copy stays but
refused on one where ours stays, an epoch we forgot refused, a same-epoch fork answered where the far copy stays and
refused where ours stays, our OFF copy yielding across the flip, our lower sibling device
holding the copy that stays; uninvited still refused; the owner exempt). Unit
`a_key_package_request_states_our_copy_of_the_group`. Unit
`a_carried_epoch_hint_invites_the_masters_repair` (only a carried `SyncRequest` with an
epoch hint invites, and only for the server group). Harness
`a15_leader_the_responder_never_repairs_the_leader_unasked` (failed before the first fix:
"the owner handed its responder a KeyPackage it never asked to be repaired with"),
`a15_leader_a_routine_probe_lets_no_responder_take_the_leaders_key_package` (the owner's
voice-join probe, then the responder's request stating the owner's own copy is refused,
and one claiming a later epoch is answered; it fails with the statement ignored: "the owner
handed its responder a KeyPackage on a request stating the owner's own copy") and
`a15_leader_a_reconnect_lets_no_responder_take_the_leaders_key_package` (the same after the
owner's connect-time sync hint), and
`a15_leader_a_0_14_responder_repairs_the_leader_right_after_its_probe` and
`a15_leader_a_0_14_responder_repairs_the_leader_after_its_connect_hint` (a request stating no
copy, as from 0.14, is answered within the window a probe or a connect hint opened; the
second was refused before the paced-hint stamp, "may not repair our leaf", no invitation
found), with units `a_paced_epoch_hint_is_kept_for_its_repair_invitation` (one entry per
(device, server) pair, none dropped) and `a_queued_epoch_hint_invites_again_when_released`.
Harness `a15_leader_a_fork_whose_copy_that_stays_is_behind_still_heals` (the silent member
fork with the side that yields two self-updates ahead; it failed with earlier epochs
refused). The fork-heal harness tests
(`a15_leader_the_6ae8032a_fork_heals`, `a15_leader_a_fork_heals_with_the_owner_away_for_good`,
the `t16_*` family, the mixed 0.14/0.15 `a15_leader_mixed_*`) stay green.

Mutation pass, first round: 6 of 6 killed: no window check, a window from any master, the
owner exemption removed (by the first unit), the stamp never set (by that unit and two
harness tests), the gate back to `may_repair_our_leaf` (by the unasked harness test), the
sync-hint stamp off (by the second unit; it survived the harness alone, since every harness
repair after a hint also follows a probe of ours, so that stamp only saves a round trip).
Stated copy, second round: 12 of 12 killed: the statement ignored (the stated-copy unit,
the routine-probe and reconnect harness tests), a missing statement refused (the stated-copy
and window units, the 0.14 harness test), our own copy answered, the fork we keep answered,
the digest compare flipped (the unit, and the owner-away fork heal), the epoch compare
flipped, the gate-flip side reversed, our lower sibling ignored (each by the stated-copy
unit), requesters stating nothing (`a_key_package_request_states_our_copy_of_the_group`),
the swarm dropping the statement (the routine-probe harness test), paced hints never noted
(the 0.14 connect-hint harness test) and the pacer keeping no hint (that test and
`a_paced_epoch_hint_is_kept_for_its_repair_invitation`). Earlier epochs, third round: 8 of 8
killed: the earlier-epoch refusal restored (the stated-copy unit and
`a15_leader_a_fork_whose_copy_that_stays_is_behind_still_heals`), a forgotten epoch
answered and our current digest compared at every epoch (each by the stated-copy unit), the
pacer noting no pair (the paced-hint unit and the 0.14 connect-hint harness test),
`welcome_back` or `send_now` not noting again (each by
`a_queued_epoch_hint_invites_again_when_released`), the event loop noting nothing from the
pairs (the 0.14 connect-hint harness test) and a carried hint never read (the queued-hint
and carried-hint units).

## Residual risk

- `view` is optional, and a modified client can leave it out. Against a modified client the
  bound is what it was before the statement: the 120 s window after one of our probes, sync
  hints or repair asks, and the responder election (only the member our election names as
  responder may act). The statement protects honest responders from acting on the window
  that routine probes open in a healthy group; it does not bind a hostile one. Every 0.14
  requester sends no statement either, so a 0.14 responder can still take the leader's
  KeyPackage within that window; that part closes as members update. A 0.14.1 device
  holding a leaf also hands its KeyPackage to its heal leader after a heal ask of its own
  (the `heal_leader` clause of its gate), which the test knob standing in for 0.14
  (`Knob::Rule014`) does not model, so with real 0.14.1 holders the residual is slightly
  wider than the mixed harness tests show.
- A stated copy cannot be checked. A requester that states a later epoch than ours, or a
  digest that differs from ours at an epoch where its copy would stay, is answered inside
  the window, as a leader that really is ahead, or holds the copy that stays, must be. A
  lying requester gets no more than the window rule gives.
- A sync request with an epoch hint goes to every member we sync with, so each of them is
  invited for the window; only the one our election names as responder may act on it.
