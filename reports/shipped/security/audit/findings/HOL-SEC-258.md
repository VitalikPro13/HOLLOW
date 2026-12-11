# HOL-SEC-258: Pins had no per-channel cap and outlived their channel

```
ID:          HOL-SEC-258
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Low         (Impact L: server state, every replica's copy and every
                         checkpoint grow without bound; pins of a removed channel
                         come back when its id is made again; no authority effect;
                         Exploitability L: needs MANAGE_CHANNELS in the server)
Category:    Resource exhaustion / Stale state
Component:   rust/hollow_core/src/crdt/server_state.rs (op_allowed, write_pin, the
             ChannelRemoved and ServerDeleted arms, retain_well_formed_channels,
             retain_foldable_pins, put_pin_back, pin_author), crdt/dominance.rs (the pin
             arm), crdt/fold.rs (FOLD_RULES, restore, frees_a_held_pin,
             enables_others, accept_join_snapshot), crdt/refold.rs and
             refold_write.rs (the pin revert), api/crdt.rs (pin_message)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-01, R-CR-03, R-CR-06, R-CR-21
Attacker:    a member whose role holds MANAGE_CHANNELS
Found:       2026-11-23 (session A's CRDT review, built by session B)
Affected:    every release with pins, through 0.14.4
Fix commit:  51a42c46, c1548540 (track e15-sec258)
Disclosure:  private until the 0.15 release
```

## Description

`MessagePinned` and `MessageUnpinned` passed `op_allowed` on MANAGE_CHANNELS alone. The
fold kept every pin it was handed: no limit per channel, no check that the channel existed
at the op's point, and any string as the message id up to the 1 MiB op bound. An unpin of
a channel that never existed still left a stamp. Removing a channel left its pins and
stamps in the state, and making a channel again under the same id showed the old pins. A
pin op older than the removal that reached a replica holding a checkpoint after the re-add
folded on top of the base and pinned into the new channel. All of it rode every owner
checkpoint, whose state is capped at 16 MiB, so the growth also crowded the one record
that compacts a server's log.

A pin also stored only (channel, message id). A message id names no author, so nothing in
the state said whose pin a post was.

## Fix

- **Cap.** A channel holds at most `MAX_PINS_PER_CHANNEL` = 50 pins (Discord's
  long-standing number, the same as the server emote cap, more than the pinned panel is
  built to page through). `op_allowed` refuses a new pin when the channel already holds 50
  at the op's own point in the fold; a pin of a message already pinned grows nothing and
  passes. A refused pin never evicts an older one. Because the fold judges every op against
  the state just before it in HLC order, every replica holding the same ops refuses the
  same pin whatever order they arrived in. An unpin folded at the tail judges a held pin of
  its channel again (and a pin a held unpin of its channel), and only then rebuilds
  (`frees_a_held_pin`); both stay in `enables_others` for the roster carve-out.
- **Channel.** A pin or unpin names a channel that exists at its point (refused, so it is
  held or parked and expires, as other channel ops are) and a message id of the shape a
  post can sign (`is_signed_id_shape`: 1 to 64 bytes of `[A-Za-z0-9_-]`). An unpin needs a
  pin of that message there at its point, so an unpin of anything else leaves no stamp.
- **Removal.** A channel's removal takes its pins, their stamps and their pinners; a server
  deletion takes all pins. `write_pin` is moot for a channel that is gone or was made again
  after the op's clock, and the base's dominance drops such a pin at the door (the channel
  window the channel-field ops already used). So a pin older than a removal never lands in
  the channel made again, whether it folds in history order or on top of a checkpoint.
- **Whole states.** A checkpoint base (and a legacy member's join snapshot) keeps only pins
  a fold would keep: of a held channel, with signable ids, each once, the first 50 in
  pin-clock order, a pinner only beside a kept pin.
- **Pinner.** The fold records who pinned each post: `pinned_by` (channel -> message ->
  master) is the author of the newest pin op in HLC order on that message, read through
  `ServerState::pin_author(channel_id, mid)`. A pin by another member later in HLC order
  names that member; an older one arriving late changes nothing; an unpin removes it. It
  is state only, no wire change, `#[serde(default)]`. The upgrade refold recovers the
  pinner of every pin whose op the log still holds; a pin whose op an owner checkpoint
  already pruned, a pin from a 0.14.x owner's checkpoint and a pin from a legacy member's
  join snapshot stay without a pinner (pinners come only from pin ops). `pin_author`
  answers only beside a pin the list holds.
- **Upgrade.** A saved state is restored as is while its saved print matches the log, so
  a state a 0.14.x build saved would keep its pins. The print now carries `FOLD_RULES`, a
  generation bumped with every change to `op_allowed`, the apply rules or the whole-state
  trims: the first start of this build folds every anchored server once from its op log,
  rebuilding pins, the cap, the trims and `pinned_by` from the pin ops still held. A legacy
  state, which is never folded, has its pins trimmed on load the way a base's are. Measured
  on a 500-member server (536 KB state, 602 ops after the newest checkpoint, debug build):
  the restore took 202 ms with the refold and 201 ms with a matching print, on the
  existing startup load path.
- **Owner re-fold.** Putting a lost device's pin write back restores R's stamp and R's
  pinner together, at the stamp's place in pin-clock order, and gives way (changing
  nothing) when R's pin no longer fits under the cap; undoing a channel R lacks takes its
  pins, pinners and pin stamps too.
- **App.** `pin_message` says why before sending when the channel already holds 50 pins.

## Interop with 0.14.x

A 0.14.x replica keeps no cap, checks no channel, keeps pins across a removal and records
no pinner. Beside a 0.15 replica of the same server it can therefore show more than 50
pins in a channel, pins with ids 0.15 refuses, and old pins in a channel made again under
the same id; a 0.15 replica refuses those ops (held, or parked for 30 days and judged again
at every rebuild) and trims a 0.14.x owner's checkpoint to what its own fold keeps. A 0.15
owner's checkpoint carries `pinned_by`, which a 0.14.x replica ignores. The difference is
cosmetic only, which pins show: pins are read by the pinned panel, by `pin_author` (0.15
only, deciding no role, membership, permission or channel access), by the owner re-fold
when it puts a lost device's pin writes back, and by dominance, which only decides whether a
pin op drops at the door. No role, membership, permission, channel access, MLS or join
decision reads pins.

## Residuals

- A legacy (32-hex, not yet checkpointed) server applies ops in arrival order, as before for
  every rule; the cap holds there at arrival until the owner's checkpoint moves it onto the
  fold (AR-10).
- Pin stamps are tombstones: a pin and unpin cycle leaves one per message, kept by every
  later checkpoint while the channel stands. An unpin of a message not pinned is refused,
  so no stamp comes without a real pin, but the cycles themselves still grow the checkpoint.
  That growth belongs to HOL-SEC-260 (tombstone churn across checkpoints), whose scope
  names pins.

- Mixed 0.14/0.15: a 0.14 replica still folds over-cap pins and unpins of unpinned ids
  that 0.15 refuses. Ops are unchanged on the wire and the catch-up digest hashes op ids
  plus signed content (`crdt/digest.rs` `id_hash`, the kept raw content hash), so the
  difference is only which pins a device shows: no digest mismatch and no re-fetch loop.
  A 0.15 checkpoint carries `pinned_by`, and since T5b `pinned_post_author`, inside its
  signed state string (`ServerCheckpoint.state`, an opaque string in `operations.rs`), which
  0.14 parses with serde defaults (no `deny_unknown_fields`) and never re-serializes, so
  0.14 still accepts it; the new field lives only in `ServerState`, `#[serde(default,
  skip_serializing_if)]`, and the checkpoint format is unchanged. The pin's companion op
  (`PinnedPostAuthor`, T5b) is unread to 0.14 and kept by `crdt_resync`; unit
  `a_companion_kept_unread_digests_like_one_folded` shows the two replicas compare equal on
  the digest. A companion 0.15 refuses from a member is kept as a served, never-applied
  row (`RowKind::Unfit`, bounded as `crdt_resync` bounds its kept ops), so it compares equal
  too: unit and harness `review_a_refused_companion_kept_unread_digests_like_one_refused`
  (no repeated hand-over, no whole-log fetch, a restart included). No test covers the
  over-cap mixed case.

## Tests

`crdt::server_state::pin_tests`: `pins_per_channel_are_capped_in_the_fold`,
`a_pin_in_an_unknown_channel_is_refused`, `a_pin_with_a_malformed_message_id_is_refused`,
`a_removed_channel_keeps_no_pins`, `a_recreated_channel_id_does_not_resurrect_pins`,
`two_replicas_in_different_orders_agree_on_pins`, `a_backfilled_over_cap_pin_is_not_stored`,
`a_pin_records_its_pinner_deterministically`,
`a_repin_by_another_member_names_the_latest_pinner`,
`review258_a_saved_pre_fix_state_agrees_with_a_fresh_fold`,
`an_upgraded_replica_refolds_once_and_recovers_pinners`,
`a_saved_legacy_state_keeps_only_foldable_pins`, `an_unpin_of_a_message_not_pinned_is_refused`,
`a_tail_pin_op_rebuilds_only_for_a_held_one_of_its_channel`,
`rebase_keeps_only_well_formed_channels`, `rebase_trims_the_base_pin_lists`,
`rebase_drops_the_pin_stamps_of_a_gone_channel_only`,
`rebase_keeps_a_pinner_only_beside_a_kept_pin`, `a_pin_put_back_keeps_its_place_and_the_cap`
(ignored, by hand: `measure_the_upgrade_refold_of_a_large_server`);
`crdt::refold_write::tests`: `review258_undoing_a_deletion_brings_the_channels_pins_back`,
`review258_a_reverted_repin_names_rs_pinner`, `review258_a_reverted_unpin_keeps_a_pinner`,
`undoing_a_channel_the_lane_made_takes_its_pin_state`. No multi-node harness test: every
transport hands CRDT ops to the one fold (`ingest_remote`), so no node path differs.
