# HOL-SEC-281: The MLS commit cache took a commit's epoch from the frame's label

```
ID:          HOL-SEC-281
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Low         (Impact L: a wrong commit sits in one member's catch-up ring at a
                         later epoch; the owner's genuine commit there reads as a fork, so
                         that member probes the owner every 10 s for up to 10 minutes and the
                         owner answers with a matching digest, and a catch-up that member
                         serves across that epoch is refused by the receiver and falls back
                         to a repair; no group state, key or message changes;
                         Exploitability L: needs a member whose commit every receiver
                         accepts, sent with a wrong epoch label)
Category:    Availability (MLS epoch catch-up, fork heal)
Component:   rust/hollow_core/src/node/crypto_handler.rs (handle_mls_commit_frame),
             rust/hollow_core/src/crypto/mls_manager.rs (MlsManager::cache_commit)
Boundary:    TB-2 (other members of a server)
Traces to:   R-E2-16
Attacker:    a member of the server with a modified client, holding a bound leaf
             whose commits pass the rules
Found:       2026-12-06 (track e15 fork review, F3(b))
Affected:    every client since the commit catch-up shipped (2026-08)
Fix commit:  396d02b4 (track e15-f3)
Disclosure:  private until the 0.15 release
```

## Description

Every member keeps a short RAM ring of the commits it merged, one per epoch, so it can
replay them to a member that missed the room broadcast (`MlsCommitCatchup`). The same ring
tells a member which commit it merged at an epoch, so that an owner commit it skips there
can be judged a fork (`note_fork_on_skip`, R-E2-16).

The receive path filed an accepted commit under the epoch the frame claimed (`MlsCommit.epoch`,
set by its sender) rather than the epoch the merge produced, and the ring kept the first
entry at an epoch. A member could send a commit that is valid at epoch N+1 labelled N+3:
receivers merged it at N+1 and filed it at N+3. When the owner's genuine commit for N+3
arrived, the ring kept the wrong bytes there. A later copy of the owner's commit (a
duplicate delivery or a catch-up entry) then read as a fork, and the member probed the
owner for up to 10 minutes. Any catch-up the member served across N+1 or N+3 was missing
an epoch or carried the wrong commit, so the receiver refused it and asked for a repair.

## Fix

The ring is fed only by commits this copy merged, under the epoch the merge produced.
`MlsManager::cache_commit` takes no epoch: it reads the group's own epoch, and is called
right after a merge. `process_commit_judged_then` feeds it on every accepted merge (a
received commit, a member's self-update the committer relays, and our own self-update
coming back), and `retry_held_commit` feeds it when a held commit merges on its retry (the
held commit keeps its frame for that, within the held bound of 8 per group for 60 s), so a
commit that never merged never takes a slot. A committer merges before it broadcasts, and
`broadcast_mls_commit` asserts that in debug builds. Our own commits feed it from
`broadcast_mls_commit` and the self-update paths after they merge. The frame's label is
read only by the skip guard. Within one copy of a group an epoch is merged once, so the
newest commit at an epoch replaces what is there and drops every entry above it; those
entries belong to a copy this one no longer continues. A new group, a Welcome and a dropped
group clear the ring.

## Interop with 0.14.x

No wire change. A 0.14.x member still files commits under their labels, which honest
committers set to the post-merge epoch.

## Residuals

None known.

## Tests

`node::crypto_handler::a16_owner_seat_tests::a_commit_labelled_with_a_future_epoch_is_cached_at_the_epoch_it_merged_into`
(RED before the fix: the ring could not bridge N to N+3, and the owner's genuine commit at
N+3 read as a fork), `crypto::mls_manager::commit_cache_tests::only_a_merged_commit_is_cached_under_the_epoch_it_produced`
(a held, a refused and a held-then-refused commit take no slot; an accepted commit, a
held commit accepted on its retry, a relayed self-update and our own self-update coming
back are filed at the epoch they produced) and `the_newest_commit_at_an_epoch_takes_it_and_drops_the_entries_above`.
