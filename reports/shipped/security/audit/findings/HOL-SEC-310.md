# HOL-SEC-310: a HEIF image sequence's item list was freed and its Exif left behind

```
ID:          HOL-SEC-310                 Status: Fixed in 0.15
Severity:    Info                        (Impact L: the Exif (GPS included) and XMP of a
                                          HEIF image sequence reach every recipient;
                                          Exploitability L: no camera puts an item list
                                          inside a movie or a motion photo's clip, so
                                          the file has to be built that way, or be a
                                          HEIF sequence sent under a video's name)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (strip_movie, strip_moov,
             strip_trak, free_meta, strip_meta_items, strip_items, metadata_items,
             item_extents, strip_heif, METADATA_MARKS)
Boundary:    TB-2
Traces to:   R-AR-11, R-RB-04, C-FILES-03
Attacker:    any recipient
Found:       2026-11-24 (focused review of HOL-SEC-308/309)
Affected:    every client since the strip shipped (HOL-SEC-150); the clip path since 0.14.3
Fix commit:  c55908c1 (0.15)
Disclosure:  published with 0.15
```

## Description

The video strip, which also walks a HEIF's movie (HOL-SEC-307) and a motion photo's
clip (HOL-SEC-308), turns `meta` and `udta` boxes into padding. A HEIF image sequence
keeps its Exif and XMP as items: a `meta` box lists them (`iinf`) and says where their
bytes are (`iloc`), mostly in `mdat`, outside the box. Padding the box removed the list
and left the bytes. So the Exif block, GPS coordinates included, and the XMP packet
went out with a motion photo's clip that was itself a HEIF sequence, with a HEIF
sequence sent under a video's name, and with a HEIF whose own movie held an item list
(in `moov`, a track, its media box or its `udta`).

Three more ways out sat beside it:

- An `mpvd` clip inside a clip, or at the top of a file sent as a video, was never
  walked, so its location stayed.
- `meco` boxes (additional item lists) were never walked or freed.
- Only a HEIF's first item list was cleaned. Another list, a picture item that holds a
  JPEG with its own Exif, an XMP packet in an `xml ` box, or a clip's boxes deeper than
  the walk went out as they were.

## Fix

The walk frees `udta`, `meta` and `meco` boxes at a movie's top level, in `moov`, in a
track and its media box, and in a timed-metadata track before that track goes. Before
it frees one, it zeroes the Exif and XMP items named by the box or by a `meta` directly
inside it, wherever their bytes lie. The box is read as ISO lays it out (version and flags
first) or as QuickTime does, and a `udta` may end in QuickTime's 32-bit zero. The zeroed
bytes are charged to the file's one budget. Each of these lists is read only inside its
own `iloc` box: a movie can hold thousands of them, and each one reading on to the end of
the file cost lists times the file (`many_item_lists_cost_what_the_file_holds`).

The file is refused when the walk cannot vouch for what it read:

- the box names an item list (`iinf`) the walk did not read: a list that does not parse,
  a list a level deeper, or a list inside another box;
- an item list does not parse, or holds a second `iinf` or `iloc` (in a HEIF's own list
  too), or a HEIF holds a second top-level `meta`;
- an Exif or XMP item has no `iloc` entry, so its bytes lie wherever they lie.

An XMP item named by a version 0 or 1 `infe`, which gives only a content type, is told
by that type and zeroed like any other.

An `mpvd` box inside a movie becomes padding: nothing plays it there.

After the strip, a HEIF that still holds the start of an Exif block or an XMP packet
anywhere outside its item list's own entries is refused. The marks are the ones the
camera raw check uses, now with the two namespaces every XMP packet declares
(`adobe:ns:meta/` and the RDF namespace), so a packet written with other prefixes counts
too. An image sequence that keeps its pictures in its movie alone, with no top-level
item list, is cleaned like the movie beside a HEIF's items and then checked the same way;
before, it was refused.

### What changed for other files

Two sets were compared input by input with the code before the fix (0a185a47).

The first set is synthetic: the 13 fixtures `strip_answers_as_0_14_did` digests, the
camera raw, CR3, TIFF and DNG fixtures, four HEIF image sequences, and every copy of
these cut short or with one byte changed (223,536 inputs). Answers changed only for HEIF
files. 192 damaged HEIC copies whose damage hid their Exif from the item clean are now
refused where they used to leave with it. Damaged copies of the sequence fixtures move
both ways: a sequence with no top-level item list is now cleaned rather than refused,
and copies whose damage leaves an item unplaced or an XMP packet partly zeroed are
refused. No raw, TIFF, DNG or video answer changed, so the two new marks refuse nothing
those strips sent before.

The second set is real third-party files, about 500 of them: Apple ImageIO HEIC, HEICS
and AVIF with GPS and XMP, depth and an HDR gain map; 13 macOS wallpapers; 63 Nokia HEIF
conformance files; 172 AOM AVIF files (Apple, Microsoft, Netflix, Link-U); the
test-heic-images and libheif sets; the repository's two motion photos; ffmpeg mp4, mov
and 3gp files. Bytes and answers are the same except for these:

- 11 Nokia conformance image sequences (C026 to C032, C036 to C038, C041) and two
  libheif sequence files, which were refused, are now cleaned (no Exif or XMP mark
  is left);
- two libheif fuzzing files (`github_367_1.heic`, `github_367_2.heic`), which were sent
  with their marks, are now refused: each names an Exif item no `iloc` entry places.

No cleaned output of either set still holds a mark. No camera HIF sample (Canon, Sony,
Nikon, Fujifilm) was available.

One gap remains. A video that is not a HEIF and keeps Exif or XMP where no walk reaches
still sends it: an `xml ` box, or a `meta` the walk never opens (one deeper than a
track's media box, or inside a box the walk does not know). The leftover check runs on
HEIF files only. Videos are large, and a chance match in their compressed data would
refuse a real one.

## Test

`media_strip::tests::the_items_a_freed_meta_names_lose_their_bytes` (nine places, each
as a video, as a HEIF sequence under a video's name, as a motion photo's clip and, where
it fits, as a HEIF's own movie; an item list that does not parse refuses),
`a_udta_ending_in_quicktimes_terminator_loses_its_items`,
`an_item_list_the_walk_cannot_read_refuses_the_file`,
`a_second_item_table_refuses_the_file` (a movie, and a HEIF whose bare-TIFF Exif a second
`iloc` or a second `meta` places), `an_xmp_item_named_by_an_early_entry_loses_its_bytes`,
`an_item_without_a_location_refuses_the_file`,
`xmp_under_any_prefixes_refuses_a_heif_or_a_raw`, `a_clip_inside_a_movie_becomes_padding`,
`exif_or_xmp_the_heif_walk_does_not_reach_refuses_the_file`,
`many_item_lists_cost_what_the_file_holds`,
`an_item_table_past_its_box_refuses_only_inside_a_movie` (a HEIF's own table still
reads on as 0.14 read it), `a_forwarded_sequence_loses_its_movies_items`,
harness `fms310_a_sequence_sent_on_leaves_without_its_movies_items`, and
`strip_answers_as_0_14_did` (new digest, the refusals above).
