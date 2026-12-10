# HOL-SEC-300: a message id named no author, so a member could take a post's place

```
ID:          HOL-SEC-300                 Status: Fixed in 0.15 (residual R1 below)
Severity:    Medium                      (Impact M: on a device that lacked the real post,
                                          another member's words stood in for it and every
                                          reply, reaction, edit, deletion, pin and file card
                                          naming its id landed on theirs; Exploitability M:
                                          needs membership and the id before the device
                                          holds the post)
Category:    Integrity
Component:   rust/hollow_core/src/node/mid_commit.rs (new), node/crypto_handler.rs
             (sign_message_versioned, verify_message_signature_v2), storage/messages.rs
             (insert_dm, insert_channel_message_judged, reconcile_dm_by_timestamp,
             repair_channel_message_sender), storage/messages/mid_sweep.rs (new),
             node/file_commit.rs (card_mid_refused), api/network.rs (mint FFIs)
Boundary:    TB-2
Traces to:   R-CH-26, R-CH-22, R-AR-08
Attacker:    a server member, or the other party of a DM
Found:       2026-11-24 (session B, track e15-t5b review)
Affected:    every client through 0.14.4
Fix commit:  8891c359, 2c8dffd6 (0.15)
Disclosure:  embargoed until 0.15
```

## Description

A message id was 32 random hex characters the sender picked, bound to no author. Every
store keeps the first row it sees under an id and drops later copies as duplicates. A
member who copied an id it saw (a reply, a pin, a link card, a sync ask) and posted under
it before a device held the real post (a fresh joiner during backfill, a device back
from a long absence, a device past its history window) left that device holding the
member's words in the post's place, dropping the real post as a duplicate, and serving
the copy onward. Every reference by id then landed on the copy: the author's own edits
and deletions were refused as another author's, and replies, reactions, pins and file
cards pointed at the copy. A different author's live copy of an id the device already
held was also shown on screen until the chat reloaded, and any member could hang a file
card under another author's post id, which then blocked that author's vault relink.

## Fix

A post minted on 0.15 or later carries an id that names its author: `m1` followed by a
12-byte nonce and the first 16 bytes of SHA-256 over `hollow-mid1`, the author's master
peer id, the context the message signature binds (`{server}:{channel}`, or the DM
recipient's master) and the nonce, 58 characters in all. The nonce rides inside the id,
which every message signature already covers, so the wire, the rows and the signed
payload are unchanged and a 0.14 app verifies, stores and serves an m1 post like any
other. The shape alone selects the rule.

- Signer and verifier refuse a post, edit or card (`ch`, `dm`) whose m1 id was minted
  for another author or context (deletions are signed by whoever deletes and are judged
  by the row gate). Live frames drop; a backfilled item is refused whole.
- Every row writer refuses the same: a channel insert returns `Refused`, a DM insert
  `MID_REFUSED`, distinct from a duplicate. No arm shows a refused copy.
- A copy of a held id, m1 or legacy, reaches the screen as a duplicate only when the held
  row is that same message (its channel or conversation and author).
- A file card under an m1 id lands only when the id names the card's author, on the Olm,
  MLS and push FileHeader arms and on synced and peeked cards.
- The app mints ids only through `mint_dm_message_id` / `mint_channel_message_id`, which
  read a cached master and never wait on the node; a new post under any other id is
  refused before it is signed.
- Once per database, a sweep removes m1 rows (with their edits, deletions and the cards
  whose sender the id does not name; reactions and the real author's cards stay) whose id
  does not name their author, as a 0.14 build may have kept them. The removed ids are then
  asked for BY ID, never from a date (a squat's date is the squatter's choice), in the
  channel or conversation the id NAMES (a squat may copy an id into another one; an id
  naming a channel we may not read, or nothing we hold, is asked of nobody): in a
  channel the catch-up's holder gets by-id asks beside it (a 0.14 app reads no ids and is
  never asked; the real post's author minted an m1 id, so it runs 0.15 or later), in a DM
  the friend is asked for the whole conversation. So the real post comes back past the
  30-day digest window too, wherever its date lies. The ask repeats once a session per
  device asked until every removed id is held again, for at most 7 days; a catch-up that
  merely ends never settles it. A channel post below where the device holds the channel
  whole (a hole, window or retention arm) is not landed by this ask.
- Written now, switched on when `legacy_014.rs` is deleted: a live frame then brings no
  NEW row under a legacy id; the refusal queues a catch-up of its scope, so such a post is
  delayed, never lost.

Where the node refuses legacy ids for new posts: at the three send FFIs
(`send_message`, `send_channel_message`, `send_file`), the only way a new post reaches the
node's `NodeCommand` send arms in production (checked by Grep of every construction of
those arms). The arms themselves take any id, a deviation from the design, because the
harness and 0.14-shaped tests send legacy ids; the signer still refuses an m1 id minted
for another author or context.

In the same track: a sibling device's DM file card was filed under our own master (Saved
messages) instead of the friend's conversation, because the header names no recipient. It
now files under the conversation of the row it hangs under, which the companion message
landed first.

## Residual (R1)

Ids minted before 0.15, and every id a 0.14 app still sends, are legacy: they name no
author. On a device that lacked the real post when another member's copy arrived, a
legacy id stays squattable BY SYNC FOREVER; the later cut-over narrows only the LIVE path,
since backfill keeps taking legacy ids (old history is legacy). Such a squat is healed
only for pinned posts (the pinner's companion op, R-CH-22). Nothing else records which of
two validly signed copies came first, so no other rule can decide between them. A held
legacy row is never replaced or shown over by a different author's copy. Posts with m1 ids
are fully protected from 0.15 on.

## Tests

Unit: `mid_commit::tests` (KAT shared with Dart through `test/mid1_vectors.json`, shape,
every bit, bounded log, catch-up queue), `crypto_handler::s300_sig_tests`,
`e15_sec300_tests` (row writers, sweep keep-cases, mark and transaction, re-ask, the
additive migration, the mint FFI, synced cards, source guards),
`file_commit::tests::a_card_under_another_authors_m1_id_is_refused`. Harness (`// e15-sec300`):
`s300_a_live_squat_is_refused_and_never_shown`, `s300_an_l2_refusal_emits_nothing`,
`s300_a_backfilled_copy_of_a_held_legacy_id_is_refused_whole_in_a_channel` and
`..._in_a_dm`, `a_squat_landed_first_heals_to_the_real_post_by_sync`,
`a_squat_landed_first_heals_in_a_dm_too`, `s300_live_refuses_a_new_legacy_id_once_interop_ends`,
`s300_a_siblings_dm_file_to_a_friend_lands_on_the_sibling`, `a_siblings_dm_card_files_under_the_friend`,
`s300_a_pushed_squat_is_refused`, `s300_a_peeked_squat_is_never_shown`,
`s300_a_dm_under_a_channel_id_is_refused`, `a_recent_squat_heals_by_the_digest`,
`s300_old_app_interop_both_ways`,
`s300_a_file_card_under_another_authors_id_is_refused_and_the_vault_relink_lands`. Dart:
`test/sec300_message_id_test.dart`.
