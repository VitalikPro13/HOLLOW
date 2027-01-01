# HOL-SEC-338: A restore by recovery phrase could leave a second lost device undecided

```
ID:          HOL-SEC-338                 Status: Fixed in 0.16.0
Severity:    Medium                       (Impact M: the owner's new device stays outside
                                          the server's encryption group and the owner writes
                                          no checkpoint for that server again, while members
                                          stay in the recovery state; Exploitability: no
                                          attacker needed, it follows the owner's own
                                          recovery when two devices were lost and one of
                                          them had done little)
Category:    Availability / lost and diverging state
Component:   rust/hollow_core/src/node/restore_flow.rs (`dropped_devices`)
Boundary:    TB-3 (own identity and its devices)
Traces to:   R-CR-13
Attacker:    none: a mistake in the owner's own recovery
Found:       2026-12-26 (a harness test that failed now and then on fast computers)
Affected:    0.14.3 to 0.15.3, every platform. Earlier releases leave the same device out,
             but their members and owner devices do not wait for it
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

When an owner loses devices, their servers have to decide which changes made by those
devices still count. The owner's app decides it. It writes a checkpoint that names the lost
devices, and we call that a settling. Until it arrives, members keep counting what a lost
device did, and the owner's own devices write no other checkpoint and do not ask for a place
in the server's encryption group.

After a restore with the recovery phrase on a new device, the app collected the names of the
lost devices from the changes it had stored. A new device refuses some changes at first,
because it does not know the server's members yet. It keeps those in memory only, and the
list did not look there.

An owner who had lost two devices could run into this. If all the second device had ever
done in a server was to change a role or to hand out the server's join lock, its name was
missing from the settling. Then

- members never ended the recovery state for that device,
- the owner's new device went on waiting for a settling that it had already written, so it
  wrote no more checkpoints and never entered the server's encryption group.

A restart did not help. No message was exposed, and nobody could cause it from outside.

## Fix

The names come from every change the app holds, the ones in memory included. One settling
can name 64 devices. If there are more, the devices that the chosen restore point rests on
come first, so changes signed in the name of made-up devices cannot push a real one out.

Servers that an older version left in this state are repaired. Once the owner's app is up to
date with the server, one of the owner's devices writes a further settling that names what
is missing. It does so at most three times per server and recovery, an hour apart, and never
while another lost device still waits for its own settling.

## Residuals

- The repair needs the owner to run 0.16.0 and one member to be online. Members on 0.15.3 or
  older take it as well.
- A lost device that the owner had removed before is named only after a week, and only once
  the owner's checkpoint decides everything that device did. A server where it does not
  stays as it is.

## Test

Unit `a_restore_drops_a_device_known_only_by_an_op_held_unstored` and
`made_up_devices_never_make_a_restore_unwritable` in `restore_flow`. Harness
`pr_f5_the_settling_drops_a_lost_device_known_only_by_an_op_held_unstored`,
`pr_f5_made_up_devices_never_push_a_lost_device_out_of_the_settling`,
`pr_f5_a_server_stuck_by_a_shipped_restore_heals_when_the_owners_app_starts`. Each rule was
switched off in turn, and a test failed.
