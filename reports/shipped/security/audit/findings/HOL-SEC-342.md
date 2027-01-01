# HOL-SEC-342: A month after an owner retired a device, their servers got no more checkpoints

```
ID:          HOL-SEC-342                 Status: Fixed in 0.16.0
Severity:    Medium                       (Impact M: the owner's servers get no more
                                          checkpoints, a device the owner links later stays
                                          outside the server's encryption group, and a
                                          member who was away can stay in the recovery state
                                          for good; Exploitability: no attacker needed,
                                          replacing a phone is enough)
Category:    Availability / lost and diverging state
Component:   rust/hollow_core/src/crdt/fold.rs (`settle_owed`),
             rust/hollow_core/src/crdt/hold.rs (`device_decided`)
Boundary:    TB-3 (own identity and its devices), TB-2 (peer <-> peer)
Traces to:   R-CR-13
Attacker:    none
Found:       2026-12-26 (work on the repair for HOL-SEC-338; the review confirmed it on the
             released code)
Affected:    0.14.3 to 0.15.3, every platform
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

Someone who replaces a phone removes the old one in Settings with "I'm retiring this
device". The app writes a record of that into each server. The record says that what the
phone did there still counts.

The record does not stay for ever. About two checkpoints later it leaves the server's log,
and the owner's own copy of it goes 30 days after that. Older changes of the phone can stay
much longer. If the phone had founded the server, the founding entry stays for good.

Then the app held a change by a device that no longer counts and found nothing that decided
about it. That looks the same as a lost device, so the app waited for a settling
(HOL-SEC-338) that nobody owed. This hit

- the owner's own device, when Hollow was started after a quiet month. It wrote no more
  checkpoints for that server,
- a device the owner linked later. It had never seen the record, so it was affected at once
  and did not enter the server's encryption group,
- a member who was away while the phone was retired and came back after the record had gone.
  Their app stayed in the recovery state.

It takes an ordinary owner and no attacker. Nothing was exposed.

## Fix

The owner's app remembers which of its devices it retired or settled, and its checkpoints
say so. That word names every device it rests on, and it ends when one of them no longer
counts. Older versions ignore it. An app that is the only one to remember a retired device
writes a checkpoint for it, so servers that were hit before the update get the word too.

## Residuals

- Where nothing remembers the retired device any more, the owner's app writes one further
  settling, up to a week after the update. Open invite links of that server can end with it
  once.
- If a second device retired the first and is itself retired later, the first one can be
  open again until such a further settling is written.
- The members and owner devices that stay on 0.15.3 or older keep the old behaviour.

## Test

Harness `retire_a_month_ago_stops_neither_checkpoints_nor_a_new_devices_leaf`. Unit
`an_owner_who_retired_the_founding_phone_still_checkpoints_a_month_later`,
`a_retire_without_a_post_window_owes_no_settling_a_month_later`,
`a_member_back_after_the_retire_aged_out_holds_nothing` and
`what_only_this_device_remembers_goes_into_its_next_checkpoint` in `settle_again_tests`.
