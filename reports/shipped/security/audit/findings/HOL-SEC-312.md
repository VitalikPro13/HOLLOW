# HOL-SEC-312: A caller could open the microphone of the person called before they answered

```
ID:          HOL-SEC-312                 Status: Fixed in 0.15.3
Severity:    High                        (Impact H: the caller hears the room of the person
                                          called while the call still rings, and nothing on
                                          screen shows it; Exploitability M: an accepted
                                          friend with a modified app, before 0.12.0 anyone
                                          who could reach the person)
Category:    Access control (missing state check)
Component:   lib/src/core/providers/call_provider.dart,
             rust/hollow_core/src/node/call_book.rs, voice_handler.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-21, C-21
Attacker:    an accepted friend, or another device of the same identity; before 0.12.0
             anyone who could get a call to the person
Found:       2026-12-22 (sweep after HOL-SEC-311)
Affected:    v0.3.1-alpha to v0.15.2-beta
Fix commit:  e902ce18, 8cfb74c8 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

A direct call starts with an invite that rings. The connection for the voices is agreed on
after the person accepts. The called app checked that such a connection offer belonged to
the call, but never that the call had been accepted.

A modified app could send its offer right behind the invite. The app of the person called
then opened the microphone and connected while it was still ringing. The caller heard the
person until they declined or the call timed out. The screen looked like any other ringing
call, apart from the microphone sign some systems show.

It was confirmed in the unmodified 0.15.2 app on Linux. A regular app never does this by
accident, because its own node holds the offer back until the call is accepted.

## Fix

A ringing call, in either direction, acts only on the signals a ringing call needs. A
connection offer, a candidate, a rebuild or a share signal that arrives earlier is dropped,
and so is an unknown one. The accepted state is checked again after every wait that comes
before the microphone opens, because the call can end meanwhile. The node drops a caller's
media signals as well, from the invite until our accept has left and again after our end.

## Residuals

Members on 0.15.2 or older stay open to it until they update. A person on an older version
can limit who is able to call them by removing or blocking friends they do not trust.

## Test

`call_accept_gate_test` (a ringing call in both directions, and a call that ends at each
step before or while the microphone opens); harness
`a_ringing_call_takes_no_media_signal_before_our_accept_or_after_our_end` and
`a_call_that_rang_us_is_ours_only_between_our_accept_and_our_end`. The same modified caller
was silent against the fixed app on Linux, and normal calls with 0.15.2 still worked.
