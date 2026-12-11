# HOL-SEC-289: a JPEG kept any block of a kind it did not know, a damaged Exif block included

```
ID:          HOL-SEC-289                 Status: Fixed in 0.15
Severity:    Low                         (Impact L: a JPEG's Exif block (GPS included),
                                          comment or other application block reaches
                                          every recipient; Exploitability L: the block's
                                          marker byte has to be damaged, or the file
                                          built that way, or one picture must lack its
                                          end and be followed by another)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (keeps_jpeg_segment,
             drops_jpeg_segment, jpeg_segment_judged, jpeg_segment_fits,
             strip_jpeg_picture, embedded_jpeg)
Boundary:    TB-2
Traces to:   R-AR-11, C-FILES-03
Attacker:    any recipient
Found:       2026-12-10 (hostile review of HOL-SEC-287, finding L4)
Affected:    every client since the strip shipped in 0.12.0 (HOL-SEC-150), through 0.14.4
Fix commit:  e3deace0 (0.15)
Disclosure:  published with 0.15
```

## Description

The JPEG strip listed the marker kinds it removed (Exif, XMP, IPTC and the other
application blocks, comments) and kept every other kind as written. A block whose marker
byte was changed, by damage or on purpose, to a kind no JPEG uses (a reserved value such
as 0x00, 0x61 or 0x7F, a JPEG extension, a hierarchical marker) was kept whole. One
changed byte in the marker of an Exif block or a comment therefore sent the block on,
GPS coordinates and comment text included.

The walk also read a picture start (`FF D8`) inside a picture as a block with a length.
When a picture lacked its end and another picture followed it, the second picture's
start was read as one block running over that picture's comment and Exif, and when its
"length" ended on a later marker the whole run was kept.

The same rule judged the JPEGs a TIFF, DNG or camera raw keeps, so a damaged marker there
left that block's payload unzeroed.

The blocks the strip kept on purpose had the same weakness on their length. A JFIF,
ICC or Adobe block whose length byte was damaged ran over the Exif block or comment after
it, and the whole run was kept. A camera JPEG whose first marker byte was damaged was not
told as a JPEG at all, so under a name outside the photo list (`.jfif`, `.jpe`, no name) it
left byte for byte. A picture whose end marker was damaged ran on as scan data over the
trailer after it (Samsung's capture data, a motion photo's clip).

## Fix

A sent JPEG keeps only the blocks a decoder reads: the frame headers (baseline,
extended, progressive and lossless, Huffman and arithmetic), Huffman, arithmetic and
quantisation tables, the restart interval, scans, the line count, a JFIF or AVI1 APP0
block, an `ICC_PROFILE` APP2 block and an `Adobe` APP14 block. Every other application
block and every comment is dropped, as before, and so is a JFXX block (no decoder reads it,
and the JPEG thumbnail it holds is never cleaned). Any other marker kind, a picture start
inside a picture included, refuses the file. libjpeg refuses those kinds as well.

A kept frame header, table, scan header, restart interval or line count must hold
exactly what its own fields say, as libjpeg checks: a frame header its component count, a
scan its 0 to 4 components, tables their sizes (8 or 16 bit, numbered 0 to 3, at most 256
Huffman codes), the restart interval and line count two bytes, arithmetic conditioning
pairs in range. An Exif block or comment whose marker was damaged into one of these kinds
fails that check and refuses the file. libjpeg accepts a line count of any length and a
short last quantisation table; no camera or phone writes either, and the strip refuses
both.

A kept application block leaves only as long as its own fields say: a JFIF block with
its thumbnail (and the `AMPF` Apple writes after it), the 14 bytes of a Motion JPEG frame's
AVI1 block, the 12 bytes of Adobe's colour transform. Whatever follows, encoder padding or
the blocks a damaged length ran over, is cut, and the walk goes on where the damaged
length ends. An ICC profile's chunks must add up to the size its header declares, or the
file is refused. A kept application block that still holds the start of an Exif block, an
XMP packet or a Photoshop resource block refuses the file. An APP0, APP2 or APP14 block
without its signature is dropped like any other application block. The JPEGs inside a
TIFF, DNG or camera raw are judged by the same rule; nothing moves there, so the bytes a
sent JPEG would not copy are zeroed.

A file starting like a JPEG whose first block holds an Exif, JFIF, XMP, ICC or MPF payload
is a JPEG whatever its marker bytes say, so a damaged one takes the JPEG walk and is
refused; `.jfif`, `.jpe`, `.jif`, `.pjpeg` and `.pjp` join the photo names. A picture that
ends without its end marker is refused when what ran on as scan data holds an Exif block,
an XMP packet, Samsung's `SEFH`/`SEFT` marks or a movie's `ftyp`.

This fix ships with HOL-SEC-287: there, a later picture of a Motion JPEG stream whose walk
fails sends nothing it did not walk, so the new refusals cannot let a later picture's
bytes out raw. In a stream, a frame without its end marker is followed by the frames after
it, each cleaned, rather than ending the stream.

### What changed for other files

435 real JPEGs were compared with the strip before the fix (HOL-SEC-287 alone,
10fbf4c3): the exif-samples and metadata-extractor-images collections, macOS ImageIO
JPEGs made from real iPhone 13 Pro Max, iPhone and Nokia HEIC files, and libultrahdr's
gain map samples (Apple's MPF gain map pictures included). 427 leave byte for byte as
before, three damaged files were refused before and are still refused, and five change,
none refused:

| Maker | Same bytes | Refused before and after | Changed |
|---|---|---|---|
| Canon | 64 | 0 | 0 |
| Nikon | 41 | 0 | 0 |
| Fujifilm | 33 | 0 | 0 |
| Sony (one file is a Canon PowerShot A5) | 32 | 0 | 2 |
| Samsung (Galaxy S to S8, Note 3 to 8, Digimax) | 23 | 0 | 0 |
| Olympus | 22 | 0 | 1 |
| Kodak | 18 | 0 | 0 |
| Panasonic | 16 | 0 | 1 |
| Apple (iPhone 4 to 6, HDR, ImageIO, gain maps) | 13 | 0 | 0 |
| Minolta and Konica | 11 | 0 | 0 |
| Pentax | 9 | 0 | 0 |
| Ricoh | 7 | 0 | 0 |
| Nokia and HMD | 7 | 0 | 0 |
| Sanyo | 6 | 0 | 0 |
| Leica | 5 | 0 | 0 |
| libultrahdr samples | 5 | 0 | 0 |
| Photoshop and other editors | 4 | 0 | 1 |
| Casio, HTC, Reconyx | 4 each | 0 | 0 |
| DJI Phantom 4, Google Pixel 2 and Nexus 4, Sigma | 3 each | 0 | 0 |
| FLIR | 2 | 0 | 0 |
| LG, Motorola, OnePlus, Oppo | 1 each | 0 | 0 |
| Other makers and test files | 84 | 3 | 0 |

The five changes: three old cameras (an Olympus D-320L, a Sony Cyber-shot and the Canon
PowerShot A5) lose a JFXX thumbnail, and the PowerShot also loses an APP0 block holding
Canon's CIFF camera data (the owner's name, the photo's original path on the card, model
and firmware), which the old strip kept because every APP0 block was kept; a Panasonic
DMC-LC70 and a Photoshop export keep the 12 bytes of their Adobe block and lose the 19 and
24 bytes their encoders wrote after it. The corpus holds no GoPro, Huawei, Xiaomi or
current Pixel or Galaxy photo.

A file of another JPEG family that starts like a JPEG (JPEG-LS, with its own frame and
extension markers) is now refused under every name, where it was sent as it was. Hollow
shows no preview of these.

The `strip_answers_as_0_14_did` digest changes only for damaged copies of its two JPEG
fixtures: 18 copies whose damaged Exif or comment marker the old strip sent with the
place are now refused, copies with a damaged marker or field in a kept block (frame
header, tables, scan) are refused (libjpeg refuses them too), copies whose damaged JFIF
signature makes that block no JFIF lose it, and copies of the Exif-only trailing picture
with a damaged Exif or end marker are refused where HOL-SEC-287 sent the pictures before
it. No copy the old strip refused is now sent, and no cleaned copy holds the place.

## Test

`media_strip::hol289::a_damaged_exif_or_comment_marker_never_keeps_its_block` (the Exif
and comment marker and the byte before each set to all 256 values, under `.jpg` and no
known name), `a_reserved_or_extension_marker_refuses_the_picture`,
`a_well_formed_picture_keeps_every_block_a_decoder_reads` (every frame kind, two-table
DQT and DHT segments, a two-chunk ICC profile, DAC, DRI, DNL, restart markers and AVI1
left as they were; JFXX dropped), `a_block_unlike_its_own_fields_refuses_the_picture`,
`a_picture_start_inside_a_picture_refuses_it` (a picture without its end followed by one
whose end lands 64 KiB later), `a_damaged_length_never_lets_a_kept_block_carry_metadata`
(JFIF, Adobe and ICC lengths), `kept_blocks_leave_as_their_fields_define` (Apple's
`AMPF`, a padded Adobe block, Exif in a thumbnail, XMP in a profile),
`a_later_picture_with_a_damaged_comment_marker_keeps_no_metadata`,
`a_damaged_first_marker_is_still_a_jpeg_under_any_name` (the first marker's two bytes
set to all 256 values under eight names), `a_picture_without_its_end_keeps_no_trailer`,
`a_frame_without_its_end_keeps_the_frames_after_it`, and
`a_jpeg_inside_a_tiff_with_a_damaged_marker_is_refused` (the TIFF walk: marker, table,
JFIF length and ICC length damage), plus `strip_answers_as_0_14_did`.
