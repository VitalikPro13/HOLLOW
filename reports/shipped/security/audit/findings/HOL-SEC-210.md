# HOL-SEC-210: The relay let a join-lock chain from before device proofs grow without one

```
ID:          HOL-SEC-210                 Status: Fixed after 0.14.1
                                          (track a15-relay, local, not released)
Severity:    Low                         (Impact M: whoever extends the tip holds the
                                          server's door and its ring control on that relay
                                          until the owner resets the lock; Exploitability L:
                                          needs a removed or stolen owner, admin or mod device
                                          that kept the change key of a lock last moved by a
                                          0.13 client, acting before anyone moves the lock)
Category:    Authorization / Write gate bypass
Component:   relay-uws/src/join_lock.h (relay_put),
             rust/hollow_core/src/node/join_lock.rs (relay_put, the harness's relay model)
Boundary:    TB-10 (the relay and the devices that write to it)
Traces to:   CLAUDE.md "server joins = the JOIN LOCK" and "device proof (track C)"; wiki
             security_write_gates join lock row; R-RS-06; AR-38
Attacker:    a device its identity removed (or a thief holding it) that still holds the
             change key of the newest lock
Found:       2026-11-20 (hostile review of track a15-relay)
Affected:    every relay since 0.14.0 (track R) holding a chain whose links carry no
             device proof
Fix commit:  not committed (a15-relay worktree, epic/0.15, embargoed)
Disclosure:  with the 0.15 release notes
```

## Description

Since 0.14 every join-lock link carries a device proof, and the relay takes a new link
only from a device its roster authority counts. The rule was written so that a chain the
relay already held from 0.13, whose links carry no proof, could keep moving the 0.13 way:
a new link needed a counted device only if it, or the link before it, carried a proof.
On such a chain a link signed with the newest lock's change key and no proof was
accepted from anyone, on its own or at the end of a resubmitted chain. A device that was
removed after it was handed that change key could so move the lock first, between its
removal and the next honest move, and the relay would then hold the door it chose and
take ring control signed by its new change key. A proofless link is never dead, so no
counted member could fork past it; only an owner reset took the server back. AR-38
recorded this window as part of the 0.13 compatibility it accepted for 0.14.

## Fix

The relay takes every new link only from a device it counts: on the extension path
every submitted link, and on the whole-chain path every link past the held newest lock.
Links it already holds are still read, so a held chain without proofs republishes and
compacts as before, and the owner's compaction or reset (always device-signed) brings it
under the 0.14 rule. Every link writer of 0.14.0 and 0.14.1 signs with its device
(`device_signed` through `owner_signed`, `mint_owner_base` and `mint_successor`), so no
0.14 owner, admin or mod is refused a move it could make before. The Rust mirror that the
multi-node harness's relay model runs changes with it.

## Test

C++ `a_link_without_a_proof_never_extends_a_held_chain` (test_join_lock.cpp; failed
without the fix: a proofless link extending a held proofless chain, the same link at the
end of the whole chain, and two of them past an older lock were all taken) and the
flipped pin "nor does a 0.13 link extend a 0.13 one (HOL-SEC-210)" in `test_dead_links`;
Rust `join_lock::tests::a_link_without_a_proof_never_extends_a_held_chain` and the same
flipped assertion in `a_removed_device_cannot_extend_a_lock_it_holds_the_key_of`. Each
keeps its controls: a counted device's link still extends the held chain, the held chain
put back is kept, a counted owner device still compacts it, a removed device's proved
link is still refused. Mutation passes: the old condition restored on the extension path
and on the whole-chain path, in C++ (relay mutants M26, M27) and in Rust (R5, R6).

## Residual risk

- A member's republish of 0.13 links the relay never held (the record was moved on
  another relay) is now refused. The owner's compaction, signed by a counted owner device,
  puts the chain back when that device holds the newest lock's change key. Otherwise the
  relay keeps the chain it holds and the client retries every 10 minutes; the owner reset
  is not reached from that state (`LockKeeper::tick_server` returns on `behind` first).
- The client-side fold of `JoinLock` operations (`JoinLockState::link_allowed`) still lets
  a proofless link extend a proofless one. Those operations are master-signed CRDT
  operations judged by the fold's device authority past the cut; this finding concerns
  the relay's chain only.
