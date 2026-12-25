# HOL-SEC-311: A connection for files or a screen share played sound its far end added

```
ID:          HOL-SEC-311                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact M: loud or unwanted sound that deafen,
                                          volume and mute did not reach, nothing read or
                                          stolen; Exploitability M: a friend or a member of
                                          a shared server, with a modified app)
Category:    Access control (media accepted with no control over it)
Component:   lib/src/core/services/screen_share_service.dart, webrtc_service.dart,
             silent_leg.dart (new), sdp_sections.dart
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-20, C-21, C-22
Attacker:    for the general connection an accepted friend or anyone in a shared server
             who is not blocked; for a share, whoever sits at the other end of it
Found:       2026-12-22 (work on share sound as a real audio track)
Affected:    v0.3.1-alpha to v0.15.2-beta
Fix commit:  a11af663, cb188d91 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

Hollow opens a connection of its own for a screen share, and another one, with no call
needed, for files and similar data between two people. Neither has a place for a voice. The
WebRTC library offers to receive sound and video unless it is told not to, and nothing told
it. So a modified app at the far end could add sound to such a connection and the engine
played it.

None of the app's controls sit on that sound. It played at full level while the person was
deafened, with the sender's volume at zero and with the sender shown as muted. On a share it
ended with the share. On the general connection there was no call to hang up, and only
blocking the person or closing Hollow stopped it.

It was measured in the app on Linux for shares in rooms and in DM calls, in both directions,
and for the general connection with no call and no share. The other platforms have the same
code.

## Fix

A share connection receives no sound, and the side that shares receives no picture either. A
general connection receives neither. Our offers ask for nothing, our answers turn off every
section the far end adds, and our own description is checked before it is used: one that
would still receive something closes the connection. A description that says it will send
media on a general connection is dropped. The fix does not depend on any volume.

## Residuals

Members on 0.15.2 or older stay open to it until they update. Their apps list empty sound
sections in every offer, so those are turned off instead of refused and files still work
between the versions.

## Test

`silent_leg_test` covers each connection and direction, among them "hears nothing from a
viewer that answers with sound", "is answered without its sound, picture kept", "drops an
offer that would send media" and "takes no media from a later offer on the same connection".
On Linux the same modified far end was silent in all 14 cases after the fix.
