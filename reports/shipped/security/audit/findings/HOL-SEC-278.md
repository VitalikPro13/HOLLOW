# HOL-SEC-278: a camera raw file other than DNG left with its location

```
ID:          HOL-SEC-278                 Status: Fixed, pending release
Severity:    Low                         (Impact L: the place a photo was taken, from the
                                          GPS IFD, XMP or a maker note, reaches every
                                          recipient, the server's vault holders included;
                                          Exploitability L: needs the sender to pick a raw
                                          file, and many raws are over the 34 MB limit that
                                          sends and vault uploads share)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (RAW_EXTS, strips_on_send,
             strip_for_send, strip_raw, strip_raw_tiff, walk_ifds, RAW_PLACE_TAGS,
             maker_note, olympus_note, note_entries, strip_cr3, empty_gps, metadata_left,
             METADATA_MARKS, RAW_IDENTITY_TAGS, IMAGE_EXTS)
Boundary:    TB-2
Traces to:   R-AR-11, R-RB-03, C-FILES-03
Attacker:    any recipient of a DM or channel post, any holder of the server's vault key
Found:       2026-12-04 (HOL-SEC-277 review, Q1)
Affected:    every client through 0.14.4
Fix commit:  pending (local branch security/hol-sec-278-raw-location)
Disclosure:  published with the release that ships the fix
```

## Description

The metadata strip picks its work by file extension. HOL-SEC-277 added TIFF and DNG, but
no other camera raw format: NEF, NRW, CR2, CR3, CRW, ARW, SR2, SRF, ORF, RW2, RWL, RAF,
PEF, SRW, 3FR, ERF, DCR, KDC, MOS, IIQ, X3F, MRW and the rest were in no list. Such a file
left byte for byte, with its GPS IFD, its XMP packet and the Exif inside its JPEG
previews, in a DM, in a channel post and in the server vault copy
(`vault_upload_file`). Some maker notes name a place as well: Nikon's LocationInfo and
barometric altitude, Samsung's location names, Panasonic's city, state, country and
landmark.

The TIFF strip could not simply take these files. Most raws are TIFF inside, but their
maker note and private tags hold the curves, white balance and black levels a raw is
developed from, and the strip's allowlist zeroes them, so the photo would lose its
colours or stop opening.

## Fix

Raw files are cleaned for location only, in place, without decoding. For a NEF, NRW,
CR2, ARW, ARQ, SR2, SRF, PEF, SRW, ORF or ORI, the strip walks every IFD the file reaches
(pages, sub-IFDs, Exif, interoperability and GPS IFDs) with the TIFF strip's walk, which
is bounded and refuses loops. Every GPS IFD is left as an empty IFD, and the values of the tags
that can name a place and take no part in developing the picture are zeroed: XMP, IPTC,
Photoshop data, GeoTIFF, the description, the Exif user comment, the free text an editor
fills (document name, page name, host computer, and the Exif 3.0 title, photographer and
editor) and Windows' title, comment, author, keywords and subject. So are the tags that
say who took the picture and when, which a sent photo of any other type loses too: the
capture, save and digitize times with their sub-seconds and time zone offsets, the artist,
copyright and owner names, the body, camera and lens serial numbers, the image's unique id
and number, its history and the original file name. Make and Model stay, because raw
decoders pick their colour handling by them. Every JPEG a page holds
(preview, thumbnail, JPEG strips, JPEG tables) is read up to its first scan, and the inside
of each segment a sent JPEG would lose is zeroed. Nothing moves, and the raw picture and
maker note stay as written.

The maker note is judged by the format's maker, from ExifTool's tag tables. Canon, Sony
and Pentax maker notes name no place and stay whole. A Nikon maker note is its own TIFF;
its LocationInfo and altitude values are zeroed. An Olympus or OM System maker note counts
its offsets from its own start, so its manometer readings (the air or water pressure and
the altitude or depth they give) are zeroed where they sit. The old Olympus note predates
the cameras with a manometer and stays whole, and a note whose readings cannot be placed
for certain is refused. Where a Samsung note's values start varies by model, so one naming
a place is refused rather than guessed at. A maker note that is not the one the format's
maker writes is refused.

A CR3 is an ISO media file. Its GPS box (CMT4) becomes a TIFF with one empty IFD, its
IFD0 and Exif boxes (CMT1, CMT2) are cleaned as above, and its XMP box becomes padding;
the maker note box, the previews and the raw data stay. A GoPro GPR is a DNG and takes the
DNG strip.

After the clean, a raw that still holds the start of an Exif block, an XMP packet (UTF-8
or UTF-16), bare RDF, or Photoshop's IPTC block or resource anywhere is refused, because
that metadata sits where the clean does not look, such as a preview inside a maker note.
A JPEG comment and bare IPTC records are too short to tell apart from picture data, so
the check does not look for them. Every other raw format (RAF, RW2, RWL, 3FR,
ERF, DCR, KDC, MOS, IIQ, X3F, MRW, CRW and the rest) is refused. A `.raw` file is refused
only when it starts like a camera file, because many tools save other data under that
name. A refused file is not sent, and the sender sees the existing notice
(`media_strip::REFUSED`).

The walk and the clean stay bounded on crafted files: the IFD walk keeps the TIFF
strip's 4,096-IFD limit, overlap check and pointer budget, and the offsets arrays the
clean reads, the values it zeroes, the JPEG headers it walks and every maker-note IFD it
reads cost at most twice the file's length.

## Residual risk

A raw keeps what the camera needs to develop it. Its IFDs keep the make and model, the
software and the lens make and model. Its maker note stays whole, because the curves and
white balance live there and each maker lays it out differently, so it keeps what it says
about the camera's owner and the time as well: the serial numbers, the owner name a Canon
can store, the artist and copyright a Pentax can store, the shutter and image counts,
Nikon's world time offset, Olympus's UTC capture time, and the world clock city. That city is coarse, at time zone
grain, but it is a place: on a Canon it is the city of the camera's current time zone, and
a Pentax keeps a home and a destination city and which of the two is current, so a
traveller who sets the destination clock sends the city of that time zone. A CR3 keeps its
maker note box, its previews and the copies of its Exif and maker note in its timed
metadata, which are not walked; Canon writes their user comment blank. A JPEG comment or
bare IPTC records inside a preview the clean does not walk, such as one held in a maker
note, stay as well. A raw under a name that is not a raw extension keeps its bytes, like
any other file.

## Test

`media_strip::hol278::a_camera_raw_reaches_the_vault_without_its_location`,
`a_cleaned_raw_keeps_its_maker_note_and_pictures` (every cleaned maker, both byte orders,
the maker note and raw picture byte for byte, a Nikon note losing only its place tags),
`camera_raw_formats_without_a_cleaner_are_refused`,
`a_raw_whose_maker_note_cannot_be_vouched_for_is_refused`,
`metadata_the_raw_clean_does_not_know_refuses_the_file`,
`a_damaged_or_crafted_raw_is_refused_in_time` (loops, huge counts, values past the end,
overlapping arrays and maker notes, every cut and one-byte change without a panic),
`a_cr3_loses_its_gps_and_xmp_and_keeps_the_rest`, `a_cr3_that_cannot_be_walked_is_refused`,
`a_chain_of_gps_ifds_loses_every_link`,
`a_gopro_raw_takes_the_dng_strip`, `free_text_tags_that_can_name_a_place_are_zeroed`,
`a_sony_pixel_shift_arq_is_cleaned_as_an_arw`, `an_olympus_note_loses_its_manometer_reading`,
`an_olympus_note_that_cannot_be_walked_is_refused`, `every_metadata_mark_left_refuses_the_raw`,
`identity_and_time_tags_outside_the_maker_note_are_zeroed`, harness
`hol278_a_camera_raw_sent_leaves_without_its_location`, and `strip_answers_as_0_14_did`
(digest unchanged). Real files from the raw.pixls.us archive (Canon EOS 6D CR2, EOS R6
CR3, Nikon D5300 NEF, Coolpix P1000 NRW, Sony ILCE-7M5 ARW, Pentax K-r PEF, Samsung NX1
SRW, Olympus E-M10 ORF) were checked with a temporary test and not committed: each
changed only in its GPS IFD, XMP, description and user comment, and every one macOS can
develop gives the same pixels before and after. The RAF, RW2, DCR and MOS samples were
refused.
