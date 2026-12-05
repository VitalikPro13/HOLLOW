# HOL-SEC-265: Membership events grew without bound per identity

```
ID:          HOL-SEC-265
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: the same checkpoint-cap consequences as HOL-SEC-260,
                         permanent for the server; Exploitability M: any member may admit)
Category:    Resource exhaustion / Denial of service
Component:   rust/hollow_core/src/crdt/members.rs (bounded), crdt/server_state.rs
             (admission_refusal_with, the self-leave and kick arms of op_allowed,
             closes_a_span, record_event), crdt/dominance.rs (the MemberBanned arm),
             crdt/limits.rs (MAX_ADMITTERS_PER_SPAN)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-30
Attacker:    any member of the server
Found:       2026-11-23 (the HOL-SEC-260 design review)
Affected:    every release through 0.14.4
Fix commit:  pending (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

Each membership span records who admitted it and what closed it. Any member may admit,
and the fold recorded every admission of a member it held: repeats by the same author,
any number of distinct admitters, admissions dated inside a span that had already closed,
and more than one leave or kick for one span. One member could therefore grow a single
identity's record, and every owner checkpoint, without bound.

## Fix

- In one span: an admission lands only in a span open at its clock, at most 16 distinct
  admitters are noted (`MAX_ADMITTERS_PER_SPAN`; three answerers race in practice), and an
  author already noted there is noted again only on a strictly newer ask (a rejoin it
  admitted without seeing the leave, which a late leave then turns into the next span's
  opener). A leave or a kick lands only on a span open at its clock: one closer per span.
  The event already held passes as a repeat.
- `members::bounded` is the one rule. It is judged in `op_allowed` (admissions through
  `admission_refusal`, leaves and kicks through `closes_a_span`) at the op's point in the
  fold, and again in `record_event`, so a path that applies without the predicate cannot
  record past it.
- A ban of an identity with no span open at its clock writes no event (a register only), and
  dominance decides such a ban by its register alone, so a replayed one does not ride every
  log.
- Records already over these bounds keep their events (never retroactive on membership);
  ops above the base are judged again by the fold-rules generation bump (R-CR-32).

## Interop with 0.14.x

A 0.14.x replica (0.14.4 included) records the extra events: repeats and second closers.
Spans derive the same membership on both, so no membership, role or ban decision differs.

## Residuals

- A 0.14.x replica may record a same-author repeat admission that moves that admitter's
  noted admission earlier, so standing order among answerers can differ between versions
  (mixed versions only).

## Tests

`crdt::member_bounds_tests`: `a_repeat_admission_by_the_same_author_adds_no_event`,
`admitters_per_span_are_capped`, `an_admission_inside_a_closed_span_is_refused`,
`a_backdated_leave_into_a_closed_span_is_refused`,
`a_ban_of_a_departed_member_is_decided_by_its_register`,
`membership_events_per_identity_stay_bounded_under_churn`.
