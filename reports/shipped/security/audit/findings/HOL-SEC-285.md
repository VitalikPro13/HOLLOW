# HOL-SEC-285: which answer may tell a phone that a server it just joined is not 18+

```
ID:          HOL-SEC-285
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Info        (Impact L: the fast path a slow join invited would have shown an
                         18+ server on a closed phone (Apple 1.2) whenever the join answer
                         left the flag out; Exploitability L: an honest owner's answer is
                         byte-budgeted, so a big server's flag op can be missing from it)
Category:    Age gate (Apple 1.2), trust source of a security bit
Component:   rust/hollow_core/src/node/age_gate.rs (owner_word, join_answer_settles),
             node/sync_ext.rs (ReplyExt.adult), node/swarm.rs (join answer arm,
             joined_answerer), lib/src/core/providers/server_provider.dart
             (_drainUpdates), lib/src/core/age_gate.dart (load)
Boundary:    TB-1 (a member's join answer)
Traces to:   R-CH-13, wiki security_write_gates section 68
Attacker:    any member or admin answering a join, or an answer parked at the relay
Found:       2026-12-07 (join timing measurement, b/joinfix item 1)
Affected:    none shipped: the risk was in the obvious fix, not in a release
Fix commit:  3f238680 (track b/joinfix)
Disclosure:  private until the 0.15 release
```

## Description

A phone with the age gate closed hides a server it just joined until a member's final
catch-up settles what the server is flagged as (`hidden_when_closed`: flagged, or not yet
known not to be). The catch-up usually ends only after the MLS Welcome, so the joined
server reached the Servers tab seconds late, and up to 5 s later still when the gate's
5 s tick fell between the join and the settle.

The obvious speed-up was to treat the join answer's fold as settling the bit when it holds
no `is_nsfw` register, or holds it as false. That is unsafe. An owner's join answer is
byte-budgeted (base, admission closure, newest ops), so a big server's `is_nsfw = true` op
can be missing from an honest answer, any answerer can leave ops out, and an absent
register proves nothing. A phone trusting it would show an 18+ server.

## Fix

The join answer gains the owner's explicit word, `ReplyExt.adult` (serde default, old peers
ignore it, old owners never send it). The owner device sets it from its own fold, and only
on an anchored server it owns. The joiner settles the bit from it only when all of these
hold:

- the answer completes our pending join;
- the server is anchored (the owner is fixed by the anchor, so no partial answer can hide a
  demotion, as it could an admin's);
- `server_rosters::place` puts the answering device under that owner (never a bare master,
  an admin, a member or a device the view does not count);
- the word is `Some(false)`;
- the answer is live: the join neither parked nor refused, and its frame sealed within the
  last 15 s, since a parked join's answer can wait at the relay past a flag set since;
- our own fold does not say 18+.

The settle lands before `ServerJoined`, so the first list read already lists the server. A
later `is_nsfw = true` op still hides it at once, since `hidden_when_closed` reads the flag
first. The owner may set the flag at any time, so its word to one joiner gives it no power
it did not have. On a phone, Dart reads the hidden set again right before each list read, so
a server Rust lists is never filed under a stale hidden set. Fresher on both layers can
only hide sooner.

## Test

Unit `joinfix_only_the_anchored_owners_not_18_plus_settles_a_join`,
`joinfix_a_stale_answer_settles_nothing`, `joinfix_only_the_anchored_owner_gives_its_word`;
harness `joinfix_the_owners_answer_settles_a_clean_server_with_the_join`,
`joinfix_an_18_plus_owners_answer_settles_nothing`, `joinfix_a_parked_joins_answer_settles_nothing`,
`joinfix_a_strangers_join_is_settled_by_the_owners_word`; Dart `test/age_gate_test.dart` and
`test/pending_join_test.dart` (the drain reads the hidden set with the list, newest load wins).
