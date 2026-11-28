# HOL-SEC-272: a channel post or change for a server with no local state skipped its live gates

```
ID:          HOL-SEC-272                 Status: Fixed in 0.15
Severity:    Low                         (Impact L: a validly signed post from someone who
                                          is not a member is stored and shown under a
                                          server id the device holds no state for;
                                          Exploitability L: the device must hold the MLS
                                          group of a server whose CRDT state it lacks)
Category:    Authorization (fail-open on a missing state)
Component:   rust/hollow_core/src/node/message_ops.rs (handle_envelope_channel_message
             and the edit, link card, delete, add and remove reaction handlers),
             rust/hollow_core/src/node/post_proof.rs (refused, change_refused),
             rust/hollow_core/src/node/file_handler.rs (header_meta_judged),
             rust/hollow_core/src/node/swarm.rs (the MLS ChannelMessage and change arms)
Boundary:    TB-1 (a peer's frame into our store)
Traces to:   R-CH-02, C-17
Attacker:    a member of an MLS group whose server state this device does not hold
Found:       2026-11-28 (builder of track T7-PUBCH, session A; confirmed by the hostile review)
Affected:    every client since the channel ingest took an optional state, through 0.14.3
Fix commit:  (the 0.15 public channels removal)
Disclosure:  published with 0.15
```

## Description

The channel post ingest took the server's state as an option. With no state, the device
proof check answered "not refused" and the moderation checks (member, may see, may post,
not muted, slow mode) were skipped, so the post was stored and shown once its signature
held. The Olm arm already dropped a post for a server it held no state for. The MLS arm
passed whatever state lookup it got, and a device can hold a server's MLS group without
its state (a leave or a failed join that left the group behind). The guest path for public
channels used the same option, which is how the hole stayed open.

The live changes to a post had the same shape. The edit, link card and add reaction gate
(`live_change_dropped`) and the device proof checks (`post_proof::refused`,
`change_refused`) answered "not refused" with no state, and the MLS change arms passed the
state lookup as it came. So an edit, link card, deletion, reaction, reaction removal or
file card for a server the device held no state for skipped the live change gate and the
device proof check. Edits, cards and deletions still had to verify against the row's
author; a reaction or a reaction removal needed only a reactor's own signature.

## Fix

The ingest fails closed: with no state it logs the drop and stores nothing, before any
other check. The MLS arm drops the frame itself for a server it holds no state for, as
the Olm arm does, so each layer refuses alone.

The change handlers fail closed the same way. Each takes the state through
`live_change_state`, which logs and drops when there is none, and `header_meta_judged`
refuses a file card for a server with no state. The gates themselves (`live_change_dropped`,
`post_proof::refused`, `post_proof::change_refused`) now take a state rather than an
option, so no caller can hand them "nothing to judge" again. The five MLS change arms (edit,
link card, delete, add and remove reaction) drop the frame through `mls_change_state`
before the handler, as the Olm change arms already did (HOL-SEC-118). Backfill keeps its
own rules: sync for a server we hold is unchanged.

## Test

`message_ops::tests::review_t7_an_mls_post_for_a_server_we_hold_no_state_for_is_not_stored`
(the ingest alone, found by the hostile review) and the source guard
`crypto_handler::tests::channel_ingest_gates_stay_wired` (both live arms drop a post for a
server with no state before the ingest).

`message_ops::tests::authz_a_live_change_for_a_server_we_hold_no_state_for_is_dropped`
(each change handler alone, with no state: a validly signed edit, link card, add reaction,
reaction removal, deletion and file card are refused and nothing reaches the UI; with the
state the same changes land) and the source guard
`message_ops::tests::authz_olm_channel_changes_need_a_server_we_hold` (every Olm and MLS
change arm drops a change for a server with no state before the handler).
