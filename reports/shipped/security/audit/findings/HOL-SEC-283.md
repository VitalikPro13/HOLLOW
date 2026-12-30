# HOL-SEC-283: a photo or video under an unlisted name left with all its metadata

```
ID:          HOL-SEC-283                 Status: Fixed in 0.15
Severity:    Low                         (Impact M: the location, capture time and camera
                                          details of a photo or video reach every
                                          recipient; Exploitability L: the file has to
                                          carry a name the strip did not list, or none)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (content_of, strip_for_send,
             read_for_send, strip_raw), rust/hollow_core/src/node/file_handler.rs
             (handle_send_file, converts_as_image)
Boundary:    TB-2
Traces to:   R-AR-11, C-FILES-03
Attacker:    any recipient
Found:       2026-12-06 (hostile review of HOL-SEC-310)
Affected:    every client since the strip shipped (HOL-SEC-150)
Fix commit:  c55908c1 (0.15)
Disclosure:  published with 0.15
```

## Description

The send path chose whether to clean a file by its extension. Photos named `.png`,
`.jpg`, `.jpeg`, `.gif`, `.bmp` or `.webp` take the image path, which re-encodes or
strips them. Every other file was cleaned only when its extension was on the strip's
lists (`strips_on_send`), and the vault upload used the same rule. Anything else was
sent as it was, so these kept all of their metadata:

- HEIF and AVIF image sequences named `.heics`, `.heifs` or `.avifs`;
- JPEGs named `.jfif`, `.jpe` or `.jif`, and multi-picture JPEGs (`.mpo`) with Exif GPS
  in each picture;
- QuickTime movies named `.qt`, and GoPro and Insta360 videos named `.lrv`, `.insv` or
  `.360`, whose MP4 holds a GPS track;
- any photo or video sent under a wrong name or none, a received file sent on included;
- a photo named `.svg`, which took neither path.

## Fix

A file is judged by its bytes. `content_of` reads the signature and then enough of the
header after it to be that format, so a text that merely starts with one ("MMORPG",
"FUJIFILM", "GIF89a", "8BPS") is no photo:

- Matroska and WebM: an EBML header naming its document type, then the Segment;
- AVI: a `hdrl` list first; WebP: a `VP8 `, `VP8L` or `VP8X` chunk first;
- JPEG: a first segment whose length the file holds with the next marker after it, or an
  Exif, JFIF, XMP, ICC or MPF payload a cut file still shows;
- PNG: `IHDR` first; GIF: a screen descriptor, its colour table and a whole first block;
- TIFF and BigTIFF: a first IFD inside the file; JPEG XL: its `ftyp` box;
- Photoshop: version 1 (PSD) or 2 (PSB), reserved zeros, and a channel count, size, depth
  and colour mode Photoshop writes;
- ISO media: a whole `ftyp` and a known box after it whose size fits (`mdat` may run past
  a cut file's end); a QuickTime movie without `ftyp`: a first box that fits, then the
  file's end or a known box;
- camera raws that are not TIFF: Olympus and Panasonic with a first IFD inside the file,
  Fujifilm with a preview pointer to a JPEG in the file, Sigma with an X3F version,
  Minolta with its `PRD` block, Canon CRW with a heap directory inside the file.

An ISO movie is a video or sound by its tracks, not its brand: every track `soun` (or a
chapter `text` track) makes it sound. A damaged movie is judged by whatever handler boxes
its bytes still show; with none, a sound brand (M4A, M4B, M4P, F4A, F4B) makes it sound
and otherwise its name decides (`.m4a`, `.m4b`, `.m4p`, `.m4r`, `.f4a`, `.f4b`, `.aac`,
`.3ga` sound, any other a video). A HEIF or AVIF brand is a photo, Canon's `crx ` a CR3.

Each format is cleaned by its strip, whatever the file is called; a file its header
claims that then does not parse is refused. Bytes no format claims keep the answer they
got before by name: refused under a photo's or video's name (damaged media), sent as they
are under any other. So a damaged file whose header no longer reads as its format (cut
before a TIFF's first IFD, a broken first JPEG segment, a changed `ftyp` size) is sent as
it is under `.bin`, as in 0.14, and refused under its own name. A camera raw extension
still picks the maker's clean, since a raw's maker note decides what in it names a place.

The send path reads every file that does not take the image path through this strip,
not only the listed ones (`converts_as_image`). A `.raw` file counts as a byte dump only
when its bytes are no photo or video either.

### Sound

A movie of sound (music, a podcast, an audiobook, a voice recording) keeps its tags as an
M4A always did: title, artist, cover. It loses only where, when and on what it was
recorded (`strip_sound`): `©xyz` and 3GPP `loci` user data become padding, and in
QuickTime's key list (`mdta`) the location keys, the capture date, make and model are
blanked and their values freed. The recording times in the movie header stayed in
0.15: on music they are the encoder's. 0.16 removes them, together with the recording dates
in user data, QuickTime's key list, an XMP packet and a `prft` box (HOL-SEC-299). A sound file whose boxes do not parse keeps its bytes unless it
still holds Apple's location key or a `©xyz` box, which refuses it. Under a video's name
(`.mp4`, `.mov`...) a movie of sound is cleaned as a video, as before.

### What else changed in this round

- A GIF is copied block by block. One cut inside a block, holding a byte that starts no
  block, or holding more than zero padding past its trailer is refused. Before, the copy
  stopped at the first `;` or copied stray bytes on, so a GIF could leave cut short.
- A Motion JPEG stream (`.mjpeg`, frames laid end to end) keeps every frame, each cleaned.
  A later frame that does not parse (a recording cut short) keeps its bytes unless they
  hold Exif or XMP, which refuses the stream. A multi-picture file (MPF: a second view, a
  gain map) still leaves as its first picture, and any other trailer still goes.
- A Photoshop large document (`.psb`, version 2) is cleaned like a PSD (its layer section
  has an 8-byte length); 0.14 sent it whole and the first round of this fix refused it.
- A file ending in Insta360's trailer (records after the last box: GPS, serial number,
  firmware; it ends with `8db42d694ccc418790edff439fe026bf`) is refused under any name.
  The layout comes from exiftool's and telemetry-parser's readers; no real `.insv` was
  tested, so a real Insta360 video is refused, not cleaned. An `.insp` photo leaves as
  its JPEG, the trailer dropped like any JPEG trailer.

### What changed for other files

Per input, against 0a185a47 (288,844 synthetic inputs: the digest fixtures, raws, HEIF
sequences, sound movies and a real two-frame MJPEG, each cut and damaged byte by byte),
under their own names: damaged GIFs are refused where they were cut; a JPEG whose damaged
trailing picture still holds Exif is refused where it was dropped; damaged MJPEG streams
(not cleaned before) are refused when the first frame breaks; damaged sound movies with
a location are refused; every other answer is the one 0.14 gave or the HOL-SEC-310 one.
Under `.bin`, against the first round of this fix: damaged files whose header no longer
reads as their format now get the by-name answer (sent as they are), as above.

1,302 real files (the HOL-SEC-310 set of about 500 photos and videos, the libheif, AVIF
and HEIF conformance trees, and ffmpeg sound, video and MJPEG files): every answer under
its own name is the one 0.14 gave, except the HOL-SEC-310 changes, the sound and MJPEG
files above and a Matroska song (cleaned like a video). ffmpeg's `isom` M4A (cover, title, a `loci` location) keeps its tags and
loses only the location; its `mp42` M4A is sent unchanged; a QuickTime recording loses
its `©xyz`, an `mdta` recording its location key. Under `.bin` each gives its own-name
answer, except six libheif fuzzing files whose signature is damaged (refused under
`.heic`, sent as they are under `.bin`, as before) and a QuickTime recording named `.mov`
(cleaned as a video under that name, as sound otherwise).

82,557 files on the build machine were swept under `.bin` (this repository, the libheif,
AVIF and HEIF trees, macOS sounds, fonts, wallpapers, `/usr/share` and the system apps'
resources): every file the rule claimed carries a photo, video or sound extension.

Every signature `content_of` knows was put in front of the repository's 6,549 text and
source files and sent as `.txt` and with no name (406,038 inputs): every one left
unchanged.

## Not covered

- Audio outside an ISO movie: MP3, Ogg, WAV and AIFF (whose iXML, XMP or GPS chunks
  stay), and Matroska audio (`.mka`, `.weba`), which is cleaned like a video (tags and
  attached files other than fonts go).
- A movie of sound's recording dates in 0.15 (header times, user data, key list, XMP;
  closed in 0.16 by HOL-SEC-299, except a date an app writes into the iTunes year tag),
  and a voice recording's title when the recorder named it after a place.
- Video formats no strip reads, which leave unchanged under any name, as since
  HOL-SEC-150: MPEG-TS and AVCHD (`.ts`, `.mts`, `.m2ts`; Sony and Panasonic camcorders
  keep GPS in the H.264 stream), ASF and WMV, FLV.
- JPEG 2000 (`.jp2`, `.jpx`), whose XMP or GeoJP2 boxes stay.
- An SVG is never changed: a photo embedded in it (a `data:` URI) keeps its Exif, and
  editors' absolute file paths stay.
- A real Insta360 video is refused (see above), not cleaned.
- TIFF-based scientific files (`.lsm`, `.svs`, `.ndpi`, `.stk`, OME-TIFF) take the TIFF
  clean under any name and lose the private tags their readers need (calibration, stage
  position, OME XML), or are refused.
- A file that starts with a whole photo and carries something else after it (a JPEG
  followed by an archive) leaves as the cleaned photo alone, as a `.jpg` did before.

## Test

`media_strip::tests::a_photo_or_video_is_cleaned_by_its_bytes_under_any_name` (17
formats under no name, `.bin`, `.txt`, `.pdf` and each name above; a photo under a
video's name and the reverse), `a_damaged_photo_or_video_is_refused_under_any_name`,
`a_file_that_holds_no_photo_or_video_keeps_its_bytes` (PDF, zip, Ogg, MP3, WAV, M4A and
text under each name above; refused under `.mp4` or `.heic`, as before),
`a_camera_raw_under_another_name_is_cleaned_or_refused`,
`a_forwarded_photo_under_another_name_is_cleaned`,
`a_text_that_starts_like_a_photo_keeps_its_bytes` (every signature followed by text, and
the review's notes starting "MMORPG", "FUJIFILM", "GIF89a", "8BPS"),
`a_gif_that_does_not_parse_is_refused_not_cut`, `a_movie_of_sound_keeps_its_tags` (five
brands, located and not, damaged, and real ffmpeg files), `a_motion_jpeg_keeps_every_picture`,
`a_photoshop_large_document_is_cleaned`, `an_insta360_trailer_refuses_the_file`,
`file_handler::tests::only_converted_photos_skip_the_send_reads_clean`, and harness
`fms283_media_under_any_name_leaves_without_its_location` (a HEIC as `photo.bin`, an MP4
with no extension, a `.jfif`, a `.heics`, a plain MP4 named `.insv`, and a text file
named `.qt` that arrives unchanged).
