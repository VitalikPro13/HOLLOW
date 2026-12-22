# HOL-SEC-298: The relay turned away a lost device on 0.12.0 before telling it to destroy itself

```
ID:          HOL-SEC-298                 Status: Fixed in 0.16.0
Severity:    Low                         (Impact M: the device keeps the identity and the
                                          messages its owner ordered erased; Exploitability
                                          L: only a lost device still running 0.12.0 can miss
                                          the order, and 0.12.1 replaced that version after
                                          eleven days)
Category:    Remote destroy not delivered
Component:   relay-uws/src/ws_handler.cpp (handle_auth), relay-uws/src/old_clients.h
Boundary:    TB-1
Traces to:   R-RS-24, R-ID-05
Attacker:    whoever holds the lost or stolen device; no action of theirs is needed
Found:       2026-12-21 (work on the relay's client floor for 0.16)
Affected:    relay 0.15.0 to 0.15.2, the official relay included
Fix commit:  47c416cb (0.16.0)
Disclosure:  published with 0.16.0
```

## Description

A person who loses a device can order it destroyed from another one. The order is signed
with the recovery phrase. The relay keeps it until the device next connects, hands it
over, and the device erases its identity and messages.

Since 0.15.0 the relay refuses apps older than 0.14. One sign of an old app is a full
login that asks for no session, the way every app before 0.12.1 logs in. The relay made
that check in the login itself and closed the connection there. Destroy orders are handed
out after a login succeeds, so a lost device on 0.12.0 was turned away on every attempt
and never heard that an order was waiting for it. The order stayed at the relay until it
expired after a year.

No other version was affected. Apps before 0.12.0 know no destroy order. An app from
0.12.1 to 0.13 logs in with a session and is refused only when it joins a room, by which
time it has its order.

## Fix

Before refusing such a login, the relay looks for a proven order for that device: one
whose phrase signature and consent it checked when the order was deposited. If there is
one, the login goes through and the order is sent. The device is still recorded as
running an old app, and its first attempt to join a room closes the connection. Once it
confirms the order, its next login is refused again. A deposit the relay cannot verify
opens nothing, and the check runs after the login's own signature, so a stranger cannot
use it to ask whether an order exists.

## Residual

A 0.12.0 app that receives the order and turns it down reconnects about once a second for
as long as the order waits. Its connections count against the limit for its address. This
was read from the 0.12.0 code and not reproduced with a real 0.12.0 build.

A relay operator's denylist, a missing license, a cooldown and a full address are still
checked before the order, for every app version.

## Test

Relay: `test_old_clients` and the live checks `old_clients_kill_login`,
`old_clients_kill_delivered`, `old_clients_kill_fetch`, `old_clients_kill_join_refused`,
`old_clients_kill_before_close` and `old_clients_kill_acked`
(`relay-uws/test/live_old_clients.inc`). On the old code the login is refused and the
checks that need it fail.
