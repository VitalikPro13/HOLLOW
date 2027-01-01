# HOL-SEC-348: On Windows a call that ended at the first ring could crash the app

```
ID:          HOL-SEC-348                 Status: Fixed in 0.16.0
Severity:    Medium                      (Impact H: the app goes on in memory that was
                                          freed, at least a crash; Exploitability L: only a
                                          friend's call rings, and it has to end within the
                                          moment the ringtone loads. No exploit was tried)
Category:    Data race, use after free
Component:   packages/audioplayers_windows (`AudioPlayer::SetSourceUrl`,
             `AudioPlayer::Dispose`, `AudioplayersWindowsPlugin`)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-31
Attacker:    a friend who calls; before 0.12.0 anyone who could reach the app with a call
Found:       2026-12-31 (the media regression gate before 0.16.0, from its crash dump)
Affected:    0.3.1 to 0.15.3 on Windows; before 0.9.4 only with a ringtone of one's own
Fix commit:  bdb61dda (0.16.0)
Disclosure:  published with 0.16.0
```

Hollow plays the ringtone on Windows with a plugin that comes from an open source project. The
plugin loads each sound on a thread of its own, so that the window does not freeze meanwhile. It
gave that thread a plain pointer to the player.

When a call is answered or ends, the app removes the ringtone's player. If the sound was still
loading, the thread went on with a player that no longer existed, and both sides could also change
the player's stored address at the same moment. Either one corrupts memory, and Windows closes the
app.

The ringtone loads in a fraction of a second, so an ordinary call rarely hits this. A caller with a
modified app can hang up at the right moment and try again as often as they like, until the person
they call blocks or removes them.

We saw it once in our own test before the release, when a call was accepted at the first ring. A
stress test that drops players while they load then crashed the plugin of 0.15.3 within four
seconds. We did not make a released app crash from another computer. macOS, Linux, Android and
iPhone use other code.

## Fix

The loading thread now shares the player, so the player goes away only when both are done with it.
A lock guards the stored address. Removing a player first ends every callback of the Windows media
engine, and a sound that finishes loading after that is released unused.

## Residuals

- Whoever stays on 0.15.3 or older on Windows stays open to it. Blocking the caller stops the
  calls.
- When Hollow closes while a sound is loading, the same thread can still outlive the window. By
  then the app is ending anyway.

## Test

`integration_test/windows_audio_dispose_test.dart` runs in the real Windows app and drops 400
players while they load. The plugin of 0.15.3 crashes in it. `test/windows_audio_plugin_guard_test.dart`
keeps the plugin's code to the rules above.
