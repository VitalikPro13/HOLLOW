# HOL-SEC-277: a TIFF, DNG, JPEG XL, Photoshop or 3GP file left with its location

```
ID:          HOL-SEC-277                 Status: Fixed in 0.14.4
Severity:    Low                         (Impact L: the place a photo or clip was taken,
                                          the camera's make, model and serial number and
                                          the capture time reach every recipient, the
                                          server's vault holders included; Exploitability L:
                                          needs the sender to pick one of these file types,
                                          which arrive as a file card rather than a photo)
Category:    Privacy
Component:   rust/hollow_core/src/node/media_strip.rs (IMAGE_EXTS, VIDEO_EXTS, strip_for_send,
             strip_image, strip_tiff, tiff_ifds, embedded_jpeg, strip_jxl, strip_psd),
             node/image_convert.rs
             (should_convert_to_webp)
Boundary:    TB-2
Traces to:   R-AR-11, R-RB-03, C-FILES-03
Attacker:    any recipient of a DM or channel post, any holder of the server's vault key
Found:       2026-12-04 (session B probe X2)
Affected:    every client through 0.14.3
Fix commit:  pending (local branch security/hol-sec-277-location-strip: e81ccd3d + e414182b)
Disclosure:  embargoed until release
```

## Description

The metadata strip (HOL-SEC-150) chose its work by file extension. A `.tif` or `.tiff`
photo was in neither list: `mime_from_ext` has no TIFF mapping, so the send path never
treated it as an image to convert, and `media_strip` never listed it either. The file
left byte for byte, with its Exif block, its GPS IFD, its XMP and IPTC data, in a DM,
in a channel post and in the server vault copy (`vault_upload_file`), at any size up to
the send limit. The audit text that said TIFF was re-encoded to WebP was wrong: the
`tif` arm of `should_convert_to_webp` sat behind the image check and could never be
reached, and the `image` crate is built without TIFF support.

Four more types leaked the same way. A DNG (an iPhone ProRAW photo saved to Files,
for example) is a TIFF and keeps its GPS IFD and the camera's serial number. A JPEG XL
keeps Exif and XMP boxes. A Photoshop file keeps Exif, XMP and IPTC resources. A 3GP or
3G2 clip is an MP4 by structure and keeps the 3GPP `loci` location box in `udta`.

## Fix

TIFF and DNG are cleaned in place, without decoding. The strip walks every IFD the file
reaches (the page chain, sub-IFDs, and the Exif, GPS and interoperability IFDs) without
recursion, at most 4,096 of them, and refuses IFDs that overlap, which also ends a chain
that loops. Each page and sub-image keeps only the tags that lay out, decode and colour
its picture (baseline TIFF, the colour filter array, the ICC profile and the DNG
rendering tags), moved up its own table. Every other tag goes, just as a JPEG loses its
whole Exif block: GPS, Exif, XMP, IPTC, Photoshop and maker data, GeoTIFF, make, model,
software, times, names, the DNG camera serial number, lens, private data and embedded
original file. Every byte no kept tag, table or picture names is then zeroed. Nothing
moves, so every offset and the file id's size stay valid, and the pixels stay as
written. A thumbnail or preview, the strips or tiles of a JPEG-compressed page and the
JPEG tables are JPEGs of their own and can carry their own Exif, XMP and comments. The
strip reads each one up to its first scan and zeroes the inside of every segment a sent
JPEG would lose. Markers and lengths stay, so decoders skip the empty segments.

The strip refuses a file it cannot clean with certainty: a BigTIFF, an IFD or value past
the end, picture data inside an IFD, removed metadata sharing bytes with the picture,
strips without lengths or with a different number of lengths, a kept tag of an unknown
type, old-style JPEG tables, and a kept JPEG it cannot read up to its first scan. The
IFD walk counts every pointer array it reads against twice the file's length, because
arrays can lie over each other and a zero pointer reaches no IFD; without that count a
crafted file of under 2 MB kept a release build busy past 20 seconds. The bytes the
strip marks and checks, the kept JPEG headers included, cost at most twice the file's
length again, the bound the other strips keep (HOL-SEC-269).

A JPEG XL in its container keeps only its signature, `ftyp`, level, codestream, frame
index and gain map boxes; a bare codestream has nowhere to keep metadata and passes
when the file is named `.jxl`, while any other photo type starting with those two bytes
is refused, as before. A
Photoshop file keeps the image resources that describe the picture (resolution, colour,
channels, guides, paths, layer groups) and loses the rest; a PSB, or a PSD whose layers
embed or link another file (a smart object, which carries its own metadata), is
refused. A 3GP or 3G2 clip goes through the MP4 strip. Every send read already passes
through `read_for_send`, so the DM send, the channel post, a received file sent on and
the vault upload all carry the same cleaned bytes. A refused file is not sent and the
sender sees the existing notice (`media_strip::REFUSED`). The dead `tif` arm is gone.

## Residual risk

Other camera RAW formats (NEF, CR2, CR3, ARW, ORF, RW2 and the like) are not covered and
still leave with their metadata. A DNG loses its XMP, so rendering hints a few apps keep
there go with it, and its `UniqueCameraModel` tag stays because DNG readers need it.

## Test

`media_strip::hol277::a_tiff_photo_reaches_the_vault_without_its_location`,
`converted_photo_types_reach_the_vault_without_their_location`,
`a_tiff_keeps_its_pictures_and_loses_every_other_tag` (both byte orders, two pages, a
sub-image), `a_dng_keeps_its_raw_picture_and_loses_its_location`,
`tiff_keep_list_is_sorted_and_names_no_metadata`,
`a_damaged_or_crafted_tiff_is_refused_in_time`,
`ifd_pointer_arrays_cost_what_the_file_holds` (a 34 MB file included),
`a_jpeg_inside_a_tiff_loses_its_own_metadata` (thumbnail, JPEG strips, lossy DNG tiles,
JPEG tables), `a_jpeg_inside_a_tiff_that_cannot_be_walked_is_refused`,
`a_bare_jpeg_xl_codestream_passes_only_as_a_jxl`,
`a_tiff_of_many_tags_and_strips_cleans_in_time`,
`a_file_named_as_a_covered_type_that_does_not_parse_is_refused`,
`a_jpeg_xl_loses_its_metadata_boxes`, `a_photoshop_file_loses_its_file_info`,
`a_3gp_video_loses_its_location`, harness
`hol277_a_tiff_photo_sent_leaves_without_its_location`, and `strip_answers_as_0_14_did`
(digest unchanged). Real files made on macOS from a geotagged photo (TIFF from `sips`,
uncompressed and LZW; tiled, big-endian and two-page copies from `tiffcp`; a PSD from
`sips`; a 3GP from ffmpeg with a location) were checked with a temporary test and not
committed: every TIFF decodes to the same pixels and `tiffinfo` shows no GPS, Exif, XMP,
make or model; the PSD decodes to the same pixels without its Exif and XMP resources;
the 3GP plays without its `loci` box.
