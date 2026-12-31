# HOL-SEC-299: A sound recording left with the time it was made

```
ID:          HOL-SEC-299                 Status: Fixed in 0.16.0
Severity:    Low                         (Impact L: the people the file was sent to learn
                                          when the recording was made, to the second in the
                                          common case; Exploitability M: an ordinary M4A
                                          recording carries it)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (strip_sound),
             rust/hollow_core/src/node/strip_stream.rs
Boundary:    TB-2
Traces to:   R-AR-11, C-FILES-03
Attacker:    any recipient
Found:       2026-12-11 (a multi-device run of the 0.16 work: the header times), then the
             review of that fix (the other dates)
Affected:    0.15.0 to 0.15.3 (0.14.4 and earlier cleaned no sound file at all, which is
             HOL-SEC-283)
Fix commit:  cf79310f, caabfbda (0.16.0)
Disclosure:  published with 0.16.0
```

## Description

0.15.0 began cleaning M4A, M4B and 3GA files (HOL-SEC-283). It removed the location, the
make and model of the device, and Apple's creation date from QuickTime's key list. Every
other date stayed in the file. The finding named the times in the movie header as a
residual, but the whitepaper said a sound recording loses its dates.

| Where the date sits | Who writes it |
|---|---|
| Creation and modification times in the movie, track and media headers | Apple's AVFoundation, `afconvert` and `say`; Android's MPEG4Writer; ffmpeg when it is given a time |
| `date` in user data | AVFoundation, when an app exports an M4A or 3GP with a creation date |
| `©day` and `yrrc` in user data, `creation_time` and `date` in the key list | ffmpeg |
| An XMP packet in a `uuid` box | defined by the format; no recorder we have a file from writes one |
| A live encoder's clock (`prft`) | ffmpeg, only when asked |

The header times are the ones ordinary recordings carry. We confirmed the AVFoundation and
ffmpeg rows with files made for this finding. The Android row comes from its source code.
No recording from Apple's Voice Memos or from a Samsung or Google recorder was tested.

Only the people in the conversation could read the date. The file is end-to-end encrypted,
so the relay could not.

A video also kept a `prft` box. Its other dates have been removed since 0.12.0.

## Fix

The strip zeroes the header times of a sound file and removes the date boxes in its user
data, every date in its key list, an XMP packet and a `prft` box. The clean that streams
files over 34 MB does the same and is checked against the first one. A large file whose
cleaned copy still holds any of these dates is refused.

The iTunes tags stay, the year of a song included.

## Residual

An app can write a full recording time into the iTunes year tag, and AVFoundation does so
when an app sets a QuickTime creation date on an M4A. That time stays, because songs keep
their release date in the same tag. A song that a converter tagged the QuickTime, 3GPP or
key-list way loses its year, since the field reads the same as a recording's date.

## Test

`media_strip::sound_dates::a_real_recording_loses_the_dates_in_its_user_data`,
`a_recording_loses_every_date_box_and_nothing_else`,
`a_songs_tags_and_year_stay_byte_for_byte`;
`strip_stream::tests::rewalk_refuses_a_recording_with_a_date_left`,
`the_sound_walker_frees_every_date_box_across_window_edges`.
