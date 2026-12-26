# HOL-SEC-330: Opening an imported archive could decode a video from someone else before a tap

```
ID:          HOL-SEC-330                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact H if the video decoder has a memory bug;
                                          Exploitability L: it needs such a bug, and the
                                          person has to import the archive and open it)
Category:    Attack surface
Component:   lib/src/ui/chat/video_message_bubble.dart,
             lib/src/core/services/video_thumbnail_service.dart
Boundary:    TB-2, TB-8
Traces to:   R-AR-19, R-AR-09, HOL-SEC-149
Attacker:    whoever made the archive
Found:       2026-12-19 (hostile review of the fix for videos in an imported archive)
Affected:    Windows and Linux 0.12.0 to 0.15.2, macOS and iPhone 0.14.1 to 0.15.2. Before
             0.12.0 every received video was decoded without a tap (HOL-SEC-149)
Fix commit:  82c9056d (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

Since the fix for HOL-SEC-149 a video somebody sent is not decoded until the person taps it. A
video of one's own is, because the app cuts its preview picture as soon as the message shows.

The viewer for imported archives used the same rule and took the sender from the archive. An
archive is a file someone else may have made, and it can name the reader as the sender of any
video in it. When the reader scrolled to that message, the app handed the video to a decoder to
cut the picture: to ffmpeg on Windows and Linux, and from 0.14.1 to the system's own decoder on
Mac and iPhone.

That alone does no harm. It let a crafted video reach the decoder without the tap that is meant
to stand in front of it. We know of no decoder bug that could have been used this way. The
flaw was found by reading, and a test on the code before the fix showed ffmpeg started for such
a video.

## Fix

A video in an imported archive counts as received, whoever the archive names as its sender. It
is decoded, or read whole for a decoder, only after a tap.

## Residuals

- People on 0.15.2 or older stay open to it until they update.
- After a tap the video is decoded, as every received video is.

## Test

`archive_video_card_test`: `an_archived_video_claimed_as_mine_waits_for_a_tap`, which failed
before the fix because ffmpeg had already been started, with a mutation of the rule.
