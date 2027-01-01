# HOL-SEC-349: On Windows, playing a broken sound file somebody sent closed the app

```
ID:          HOL-SEC-349                 Status: Fixed in 0.16.0
Severity:    Low                          (Impact M: the app closes and loses nothing that
                                          was saved; Exploitability M: anyone who may send
                                          the person a file can do it, but the person has to
                                          press play each time)
Category:    Denial of service
Component:   packages/audioplayers_windows (`AudioPlayer::SetSourceBytes`), reached from
             lib/src/ui/chat/audio_message_bubble.dart (`_playFrom`)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-31
Attacker:    anyone who can send the person a file, in a channel or a direct message
Found:       2026-12-31 (review of the fix for HOL-SEC-348)
Affected:    0.12.0 to 0.15.3 on Windows
Fix commit:  bdb61dda (0.16.0)
Disclosure:  published with 0.16.0
```

A sound file in a chat has a play button. When Windows refuses to open the file, the app tries
once more and hands the player the file's bytes directly. This second way came with 0.12.0.

The Windows plugin did not check whether Windows could make a sound from those bytes. For bytes
that are no sound it got nothing back, used it all the same, and the app closed. A file that only
carries the name of an MP3 or WAV was enough.

It happened only on play, never when the file arrived or was shown.

## Fix

The plugin checks both steps and reports an error, and the app stays open.

## Residuals

- Whoever stays on 0.15.3 or older on Windows stays open to it. Not pressing play avoids it.

## Test

`integration_test/windows_audio_dispose_test.dart` hands the player 20,000 bytes that are no sound.
The old plugin closes the app, the new one answers with an error. We found the way from the chat to
the plugin by reading the code and did not send such a file between two released apps.
