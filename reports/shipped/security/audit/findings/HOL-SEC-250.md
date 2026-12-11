# HOL-SEC-250: The live DM reaction removal arm never checked which row it named

```
ID:          HOL-SEC-250                 Status: Fixed (track e15-sec247, 0.15, embargoed)
Severity:    Low
Category:    Authorization
Component:   node/swarm.rs (MessageEnvelope::RemoveReaction, sid None)
Boundary:    TB-2 (peer devices)
Traces to:   R-CH-21
Attacker:    a friend or any device with an Olm session
Found:       2026-11-22 (e15-sec247 design and its review)
Affected:    every release through 0.14.4
Fix commit:  fcb2564f (track e15-sec247, 0.15)
Disclosure:  private until 0.15 ships
```

## Description

A DM reaction removal was judged by its signature alone. The add arm asks
`dm_reaction_target_ok` (a row of the reactor's conversation with us); the removal arm did
not, so a removal could name any message id, another conversation's row or a channel post,
take the reactor's own reaction off it and leave a removal record there.

## Fix

The removal arm asks `dm_reaction_target_ok` before `remove_reaction`, as the add arm does.

## Tests

harness `s247_a_dm_reaction_removal_names_only_a_row_of_that_conversation`.
