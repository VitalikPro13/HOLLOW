# HOL-SEC-334: In a 1:1 call the camera could stay on after a press on Camera that had to wait

```
ID:          HOL-SEC-334                 Status: Fixed in the release after 0.15.3
Severity:    Low                         (Impact M: the other person in the call may see
                                          someone who pressed "off"; Exploitability L: it
                                          takes two quick presses, or one as the call ends,
                                          and nobody outside the computer can aim at that)
Category:    Privacy, a control that did the opposite of what was pressed
Component:   lib/src/core/services/voice_service.dart (`toggleVideo`),
             lib/src/core/providers/call_provider.dart (`toggleVideo`)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-29
Attacker:    none: a race on the person's own device
Found:       2026-12-25 (hostile review of the camera blur, #31)
Affected:    0.8.0 to 0.15.3, 1:1 calls, every platform
Fix commit:  not merged yet
Disclosure:  published with the release that carries the fix
```

## Description

Turning a camera off takes a few steps in the WebRTC library, and the button keeps saying
"on" until they are done. A second press in that time was not dropped. It waited for the
first one, then looked at the camera, found it off, and turned it on.

The app had already told the other person that the camera was off. It did not take that back,
because for the second press the camera had been on before and was on after, so nothing seemed
to have changed. The picture went out with the next offer of that call, encrypted as always.
The person's own screen showed the camera as on again.

There was a second case at the end of a call. The Camera button works until the call is
completely closed. A press on "on" in that short time opened the camera after the app had
already collected everything it was going to stop. No picture was sent, but the camera and its
light stayed on until the next call.

Voice rooms and meetings did not have this problem. There the app decides what a press means
at the moment it is made.

We found both cases in the source. Tests reproduced them on the code before the fix. We did not
try them in a released version, and nobody has reported them.

## Fix

A press now carries what it asks for, "on" or "off", from the button down to the camera. A
second "off" finds the camera off and does nothing. The app compares the camera's state after
the wait, so the other person hears about every real change and about nothing else. A press
that waited until the call was over does not reach the next call. Once a call starts to close,
Camera does nothing any more.

## Residuals

- Someone on 0.15.3 or older keeps the old behaviour for their own camera.
- Pressing twice while the camera is still turning on leaves it on. The button says "Turn on"
  both times.

## Test

`camera_mode_provider_test`, group "their last press counts, whatever holds the camera
meanwhile": "off pressed twice is off", "off pressed while the camera is opened again",
"off pressed while the camera fails to open again", "off pressed as a dead filter ends the
camera", "a press that waits never reaches the next call". The end of a call: the group
"pressed while the call is ending".
