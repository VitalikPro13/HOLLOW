# HOL-SEC-234: A member a settling drops could keep the server's join key

```
ID:          HOL-SEC-234                 Status: Fixed in the release after 0.14.3
                                          (track a16-sec234, 2026-11-26)
Severity:    Medium                      (Impact M: a member the owner's restore drops,
                                          typically one the stolen device let in, keeps a
                                          working invite key, so it can ask to join again or
                                          hand the link to others, which the restore's key
                                          change exists to stop; Exploitability M: needs a
                                          phrase restore of an owned server from members'
                                          witnesses, the dropped member online or syncing
                                          with a member while the restore waits for the
                                          person's pick, which is the normal F5 timeline)
Category:    Authorization / Key management
Component:   rust/hollow_core/src/crdt/settle.rs (settling_json_on, key rule),
             rust/hollow_core/src/node/sync_handler.rs (broadcast_op_mls_first)
Boundary:    TB-2 (other members of a server)
Traces to:   CLAUDE.md "server joins = the JOIN LOCK ... Invite reset (JoinKeySet, owner
             only) retires the old key="; wiki security_write_gates §80 ("The join key
             after a settling"); R-CR-10
Attacker:    a member the cut-off device admitted after the person lost it (an accomplice
             of whoever holds that device), with an unmodified client
Found:       2026-11-26 (two reviewers by reading; proven by the harness test below)
Affected:    0.14.3
Fix commit:  (lead fills in)
Disclosure:  with the release that carries the fix
```

## Description

When a fresh install restores a server the person owns from members' witnesses (the F5
path), it holds the server again long before the person picks a restore point. In that
window its fold lists no join key it trusts (the one in force was set by the cut-off
device), so the owner's missing-key tick set a new one. That key went to the members of the
day, and the members, still holding the server under the recovery hold, serve every peer the
hold keeps, so a member the coming settling drops got it too. When the person then picked
the point, the settling's key rule kept that key: it was our master's, from a counted device,
after the cut-off. The dropped member therefore held the settled server's invite key after the
settling, and the settled key never changed. The same held for an invite reset the owner made
during the hold.

The MLS side was guarded only by `seats_only_members`, which counts a seat the recovery hold
keeps: a key, door or checkpoint sent while the sender's own hold kept a dropped member's
leaf would have reached that leaf over MLS.

## Fix

The key rule lets a key stand only when the settling it stands on put it in force: the
settling's base is itself a settling whose state holds that same key (`key_from_settling`).
Any other key, an invite reset or the missing-key tick during the hold included, may have
reached members the settling drops, so the settling mints a fresh key inside the settled
state. It publishes that key after the settling itself (checkpoint, `SettleSign`, settling,
key), so no member folds it while its recovery hold still keeps the dropped members. A key a
first settling set still stands at a second owner device's settling, so two devices rotate
once each, as before. Since an owner checkpoint or an invite reset leaves no settling
holding the key in force, the next settling after one rotates the key once more.

While a server is in recovery at a member, an op that carries the join key or a door
(`JoinKeySet`, a `JoinLock` with its door, any `ServerCheckpoint`) goes to a peer only when
the new view counts that peer's admission, through every admitter back to the owner or the
base (`ServerState::takes_secrets`, `may_hand`). Fold membership is not the test: under the
part A hold the fold still seats every member the dropped device admitted. The rule holds
on every path that hands such an op out: the MLS copy (`secret_may_ride_mls`), the Olm twin,
the sync answers (digest, full page, vector), the join answer, re-sent unsent ops and the
floor's carry to KEEP; a checkpoint the member held before its recovery began (the base it
recorded at the trigger, that base's lineage, or one it first folded earlier) is exempt,
since every member of that day held it. Every other op still reaches the members the hold
keeps. The server stays joinable: members the view admitted get the key set for the hold
and can hand out links, and so do the newcomers they admit with a key set since the owner's
cut; one let in after the cut on a key from before it gets none, since the settling drops it
(HOL-SEC-235).

Such an op never floods the WebRTC gossip mesh, at its author or at any member that
ingests it (a receiver re-flooded every new op), and a member prunes from its overlay every
peer the fold no longer keeps, before every broadcast it authors and after every ingest that
adds an op or rebuilds, so no flood reaches it; before, only leaving the room pruned a
neighbour. The data channel stays open, as on a room leave, since it may carry a DM.

## Test

Harness `a_restore_settling_reaches_no_member_it_drops_live` (F5 restore: before the fix the
dropped member held the settled key, `K, dropped by the settling, received Some("the fresh
join key")`; after it neither the key, nor the settled checkpoint, nor any key op the owner
set since the recovery began reaches it, MLS or Olm, while the kept member gets the key),
`a_settling_reaches_no_member_it_drops_live` (the same for a recovery typed on the owner's
other device, which holds the group), `sec234b_a_kept_member_and_its_newcomer_get_the_key_during_the_hold`
(joinability), `rev234_a_join_key_taken_over_olm_never_floods_the_mesh` (the reviewer's RED
test: a member re-flooded a key it took over Olm), `sec234b_a_kicked_member_leaves_the_mesh_before_the_reset_reaches_anyone`
(kick then reset over Olm before any PeerLeft: the kicked member leaves the overlay, the reset
floods nowhere, the next op skips it), `an_invite_reset_after_a_kick_never_reaches_the_kicked_member`;
units `a_key_set_outside_a_settling_never_stands` (fails without `key_from_settling`; the key
goes out last), `a_secret_rides_mls_only_under_a_tree_the_fold_seats` (part A seat included),
`during_a_hold_only_a_member_the_new_view_admitted_takes_a_secret`,
`a_hold_hands_a_member_it_only_keeps_no_secret_set_since` (a hold that outlives the settling
which dropped the member), `a_sync_answer_during_a_hold_hands_the_key_only_to_a_member_the_view_admitted`
(digest and full page), `a_join_answer_during_a_hold_hands_the_key_only_to_a_newcomer_the_view_admitted`,
`a_re_sent_secret_reaches_only_a_member_the_view_admitted_during_a_hold`,
`during_a_hold_the_olm_twin_of_a_secret_reaches_only_a_member_the_view_admitted`,
`the_floor_carry_hands_a_member_only_the_hold_keeps_no_secret_set_since`,
`the_author_prunes_a_neighbour_its_fold_no_longer_keeps_before_it_floods`,
`a_receiver_prunes_a_neighbour_its_fold_no_longer_keeps_after_an_ingest`, and the existing
`a_settling_of_an_owned_server_sets_a_fresh_key_unless_ours_stands`,
`pr_f5_two_owner_devices_rotate_the_key_once`.

## Residual risk

- Members cannot know the person's T while the restore waits, so a member the lost device
  admitted before T, whom the settling keeps, also gets no key set during the hold until the
  settling lands (it keeps every other op).
- A member seated by a checkpoint the owner's still-counted device wrote after the loss
  (a compaction after the lost device admitted it) passes the rule during the hold; the
  settling still rotates the key it may have seen.
- A key in force from before the loss that a still-counted owner device set kept admitting
  during the hold (only one the lost device set was refused): fixed as HOL-SEC-235.
- A server settled by 0.14.3 keeps the key that settling left in force until its next
  settling or an invite reset.
