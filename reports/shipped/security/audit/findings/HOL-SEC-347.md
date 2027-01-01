# HOL-SEC-347: A stolen device removed as retired could go on posting and acting as its owner

```
ID:          HOL-SEC-347                 Status: Fixed in 0.16.0
Severity:    Medium                       (Impact H: posts from the stolen device are
                                          accepted without a real end date, and a server
                                          change it signed earlier and held back still
                                          counts, with the owner's rights; Exploitability L:
                                          a device stolen from an owner while usable, a
                                          modified app that prepares this before the
                                          removal, and an owner who picks "I'm retiring this
                                          device" and not "It was lost or stolen")
Category:    Access control
Component:   rust/hollow_core/src/crdt/verdict.rs (`endorse_from_base`,
             `carried_posts_until`), rust/hollow_core/src/crdt/fold.rs (`eligible_bases`),
             rust/hollow_core/src/crdt/hold.rs (`endorsed_by_new_view`)
Boundary:    TB-3 (own identity and its devices), TB-2 (peer <-> peer)
Traces to:   R-CR-13, R-CH-09
Attacker:    whoever holds a stolen device of a server's owner
Found:       2026-12-30 (third review of the fix for HOL-SEC-338 to 342)
Affected:    0.14.0 to 0.15.3, every platform; the part about the join key 0.15.0 to 0.15.3
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

Settings offers two ways to remove a device. "It was lost or stolen" undoes what the device
did after it was last in the owner's hands. "I'm retiring this device" is for a phone that
was replaced or sold, and what it did stays.

For the second way, the owner's checkpoints carry two lists: until which date posts of a
retired device count, and which of its server changes count although they arrive late. Each
entry names the device that made it, but it is not signed.

A stolen device of the owner that still counted could write a checkpoint with entries about
itself, and name another device of the owner as their author. If the owner then removed it
as retired, those entries took effect:

- Posts from the stolen device were accepted up to the date it had chosen, the year 2255 for
  example.
- A server change it had signed before and held back still counted when it was sent later,
  with the rights of the owner.
- A longer line of checkpoints it had held back could take the place of the one the owner
  stood on.
- From 0.15.0 on, a member that the device had let in could still be handed the server's
  join key while the owner's loss was being decided.

The next honest checkpoint copied the entries, so they stayed.

Removing the device as lost or stolen never had this effect, and the dialog says to pick
that when somebody else could still use the device. We reproduced the posts and the
held-back change on the released code in tests. Nobody has reported it.

## Fix

What a checkpoint says about the device that wrote it no longer counts anywhere, for a post,
a change, a checkpoint or a key. A new checkpoint does not carry such an entry on.

## Residuals

- If another device of the owner already copied such an entry into its own checkpoint before
  the update, the entry still counts, because nothing in it shows where it came from.
- A stolen device that still counts can still vouch for a checkpoint of a second device of
  the same owner. That ends when the stolen device is removed.
- Members on 0.15.3 or older keep the old behaviour until they update.

## Test

Unit `an_ordinary_removal_ends_what_the_phone_wrote_for_itself`,
`a_stolen_phones_checkpoint_makes_none_it_held_back_eligible`,
`an_honest_checkpoint_drops_what_a_device_says_of_itself` and
`a_stolen_phones_word_never_ends_an_away_members_hold` in `settle_again_tests`.
