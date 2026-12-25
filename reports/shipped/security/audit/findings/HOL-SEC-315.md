# HOL-SEC-315: The other person could end a call on screen while its microphone stayed open

```
ID:          HOL-SEC-315                 Status: Fixed in 0.15.3
Severity:    High                        (Impact H: the call looks over, and the other
                                          person goes on hearing the microphone;
                                          Exploitability M: the other side of a call that is
                                          already running, with a modified app)
Category:    State not cleaned up
Component:   lib/src/core/providers/call_provider.dart,
             lib/src/core/services/voice_service.dart
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-21, C-21
Attacker:    the other person in a direct call
Found:       2026-12-22 (fix round of HOL-SEC-312)
Affected:    v0.3.1-alpha to v0.15.2-beta, by reading the code of every tag
Fix commit:  468c5046 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

A decline or a "busy" belongs to a call that still rings. The app also took one that arrived
in a running call. It then removed the call from the screen, but left the microphone and the
connection open.

A modified app could send one in the middle of a call. The person saw the call end and had
nothing left on screen to hang up, while the other side stayed connected to their
microphone. Another direct call, or closing Hollow, ended it.

It was shown by a test on the released code and not run in the app.

The same work closed an ordinary fault of this kind: a microphone, camera or connection that
finished opening after its call was gone, for example behind a permission prompt, was kept.

## Fix

Every way a call ends closes its media first, a decline or a busy included. Each build of a
call's media is numbered, and what arrives for an older one is closed at once.

## Residuals

Members on 0.15.2 or older stay open to it until they update.

## Test

`call_accept_gate_test` ("a call that ends on the way" by a reject and by a busy closes the
microphone) and `voice_build_race_test` ("a redial answered while the first mic prompt is up
leaves no mic open", "a camera still opening as the call ends is closed").
