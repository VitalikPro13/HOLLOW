# HOL-SEC-287: a damaged sound movie or Motion JPEG left with its location

```
ID:          HOL-SEC-287                 Status: Fixed in 0.15
Severity:    Low                         (Impact M: the place a recording or clip was
                                          made reaches every recipient; Exploitability L:
                                          needs a damaged or oddly laid out file that
                                          holds a location)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (content_of, known_box,
             strip_for_send, strip_sound, sound_places, cut_mdat, recorder_keys,
             strip_capture_keys, names_a_place; strip_jpeg, strip_jpeg_picture,
             cut_segment_kept)
Boundary:    TB-2
Traces to:   R-AR-11, C-FILES-03
Attacker:    any recipient
Found:       2026-12-10 (reading the HOL-SEC-283 sound clean, track B/loci; the
             hostile review of the fix found shapes 2, 3 and 7)
Affected:    no released client: the sound clean, the Motion JPEG frame walk and
             the box test in content_of all arrived with the HOL-SEC-283 fix in the
             0.15 line (c55908c1c, Dec 6, in no tag); 0.14 sent such a sound file
             whole (HOL-SEC-283) and ended a JPEG at its first EOI, so a later
             picture never left
Fix commit:  10fbf4c3 (0.15)
Disclosure:  published with 0.15
```

## Description

A movie of sound (an M4A, M4B, 3GPP or QuickTime recording whose tracks are all sound)
keeps its tags and loses only where and on what it was recorded: `©xyz` and 3GPP `loci`
boxes and the location, capture date, make and model keys of QuickTime's key list
(`mdta`). A Motion JPEG (pictures laid end to end) keeps every picture, each cleaned.
R-AR-11 refuses a file the clean cannot account for. In the 0.15 line before this fix,
a damaged file of either kind could leave with its place:

1. Sound, a walk that failed was ignored. `strip_sound` then cleaned nothing and leaned
   on a byte scan that knew only Apple's location key and a `©xyz` header. A recording
   written `moov` last and cut inside it, or with a track that overruns its `moov`, kept
   its `loci` and coordinates (a real ffmpeg M4A cut inside its `moov` included).
2. Sound, a recording written `moov` first and cut inside its `moov` (Android and
   faststart files cut in transfer) was not recognised as a movie at all: the box after
   `ftyp` ran past the file's end, `content_of` claimed nothing, and the file left
   unwalked under `.m4a`, `.m4b`, `.3ga`, no name or `.bin`.
3. Sound, a recording written `mdat` first whose `mdat` size ran past the file's end was
   read as "cut in its samples" although its whole `moov` lay inside that size: nothing
   was walked, and its model and capture date always left (a location unless the scan
   knew its shape).
4. Sound, a recorder key list whose item list (`ilst`) did not parse, was missing, or
   held a value naming no key: the location key's name was blanked, the value (the ISO
   6709 coordinates) stayed, and the scan then judged the file clean.
5. Sound, a `meta` that parsed to no handler was taken for one holding no key list, and
   user data at the top level (a `udta`, `meta` or `meco` beside `moov`) was never
   walked; a `loci` or a location key there left unless the scan knew its shape.
6. Motion JPEG, a later picture whose walk failed (a stream cut short inside its header)
   was appended RAW whenever the byte scan saw no Exif, XMP or IPTC mark. Its comment
   (COM) and maker blocks (APPn, such as the GPS GoPro writes in APP6) left with it.
7. Motion JPEG, a later picture whose walk stopped early for any reason that looked like
   a cut (a kept block's length raised past the file's end, or a missing EOI so the next
   picture's start read as a block) sent every byte after that point unread, including
   the next pictures' COM and APPn blocks.

## Fix

A failed walk refuses the file, and nothing the walk did not read leaves on a byte
scan's word; the scan stays a second guard.

Sound: `known_box` takes a `moov` after `ftyp` (or after a QuickTime file's first box)
whose size runs past the end as a movie cut short, as it already took an `mdat`, so the
sound or video walk sees it and refuses it; any other kind must still fit, its size
summed with a check. A sound name (`.m4a`, `.m4b`, `.3ga` and the
like, not `.aac`, which is usually a raw ADTS stream) over bytes no format claims is
refused, as a video name already was. `sound_places` propagates every walk error; the
one cut it reads as whole is a last top-level `mdat` running past the end AFTER a
`moov` the walk read, since the sound clean never reads samples. Such a recording leaves
with its bytes when the walk found no place, recorder key list or `©xyz`/`loci` box, and
is refused otherwise (it is never edited). User data at the top level is walked like the
`moov`'s. `recorder_keys` refuses a `meta` with no readable handler; `strip_capture_keys`
refuses blanked keys whose values it cannot find and any value naming no key. The scan
(`names_a_place`) also knows a `loci` header and any key list entry naming a location.

Motion JPEG: a later picture whose walk fails ends the stream where the walk stopped,
with only what it cleaned, when the stop is the file's end inside a block a sent JPEG
keeps (tables, frame and scan headers, JFIF, ICC, Adobe) or the start of the next
picture (a picture start inside a later picture is no block). Any other stop (a cut
inside a block a sent JPEG drops, a length under 2, no marker) refuses the stream.

## Behaviour changes

- A cut recording whose bytes no format claimed (shape 2), an `mdat`-first one with a
  broken `mdat` size, one cut before its `moov` (an `ftyp` and a cut `mdat` alone) and a
  `moov` after `ftyp` whose size would wrap are refused under every name (a sound name
  or `.bin` sent them whole before).
- A sound movie whose track overruns its `moov` is refused (it was sent as it was).
- A cut Motion JPEG leaves cleaned up to the cut instead of with the cut picture's raw
  bytes, or is refused where the cut fell inside a block a sent JPEG drops.

## Residuals

- Fail-closed regressions against 0.14, left for later: an M4A with an ID3v1 tag or other
  bytes appended after its last box, and one holding an empty or handler-less `meta`, are
  refused (0.14 sent every M4A whole).
- Damage to the place's own name (the `©xyz` kind or the word "location" in a key) makes
  it an unknown box or key, which keeps its bytes. Inherent to cleaning by name.
- Under `.bin` or another name no format uses, a recording whose `ftyp` or `moov` header
  itself is damaged, or a QuickTime file without `ftyp` cut inside its first box, is bytes
  no format claims and leaves as it is. It is refused under a sound or video name, except
  `.aac`: a raw ADTS stream is the usual `.aac`, has no container to hold a place, and is
  sent as it is (an M4A misnamed `.aac` is still classified and walked).
- A recording laid out moov, mdat, then a top-level user-data box, whose mdat size is also
  damaged, hides that box inside the cut mdat, where only the marker scan guards it: a usual
  `©xyz` or `loci` is caught, a make or model key list there would leave. It needs this
  unusual layout plus damage.
- Out of this change (released code, its own finding): a single JPEG keeps reserved or
  unknown marker kinds and reads a picture start inside its header as a block.

## Test

Sound: `media_strip::hol287::a_damaged_movie_of_sound_holding_loci_is_refused`,
`a_real_recording_cut_inside_its_movie_is_refused` (real ffmpeg M4A),
`a_movie_of_sound_whose_walk_fails_is_refused`, `a_key_list_that_does_not_parse_is_refused`,
`a_meta_box_that_does_not_parse_is_refused`,
`a_place_where_the_sound_walk_does_not_look_is_refused`,
`a_clean_recording_cut_short_keeps_its_bytes`,
`every_damaged_copy_of_a_located_recording_is_refused_or_clean` (every cut and five
values at every byte, under `.m4a`, `.3ga` and `.bin`; every cut inside the `moov`
refused), `an_mdat_first_recording_whose_mdat_runs_past_the_end_is_refused`,
`a_place_in_top_level_user_data_is_cleaned`,
`capture_keys_whose_values_cannot_be_placed_are_refused`,
`tests::a_movie_of_sound_keeps_its_tags` (an overrunning track is refused) and
`offset_sums::a_box_with_a_64_bit_size_past_u64_is_refused`.
Motion JPEG: `hol287::a_motion_jpeg_cut_inside_a_later_picture_loses_its_metadata`,
`a_motion_jpeg_damaged_inside_a_later_picture_sends_nothing_unwalked` and
`tests::a_motion_jpeg_keeps_every_picture`. `strip_answers_as_0_14_did` changes its
digest for the Motion JPEG shapes only; the test's comment names the changed answers.
Mutation pass (29 mutants on the combined tree, with the offset-sum fix): 28 killed. The
survivor writes the 32-bit box sum unchecked, which can only wrap on a 32-bit build, as
in that fix's own pass.
