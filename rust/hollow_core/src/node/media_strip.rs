//! Location and capture details come off a photo or video before it is sent
//! (C-FILES-03).
//!
//! Containers are edited, never decoded. A video keeps every byte position: a
//! metadata box or element becomes padding of the same length, so chunk
//! offsets and the size committed in the file id stay valid. A still image loses its metadata segments and keeps only its
//! orientation, which changes how it displays; a TIFF or DNG keeps every byte
//! position too, its removed tags' bytes zeroed; a camera raw loses only what
//! names a place, since its maker data renders it. Media that does not parse is
//! refused, never sent with whatever it carries; any other file keeps its bytes.
//! A file is judged by its bytes: its name decides only what bytes no format
//! claims, and which maker's clean a camera raw takes. A movie of sound keeps
//! its tags and loses only where, when and on what it was recorded (HOL-SEC-283).

use std::ops::Range;
use std::path::Path;

/// What the sender sees when a photo or video could not be cleaned.
pub(crate) const REFUSED: &str =
    "Could not remove the location and camera details from this file, so it was not sent";

/// Names a video goes by: they decide only for bytes no format claims, where
/// a damaged video is refused rather than sent (HOL-SEC-283).
pub(crate) const VIDEO_EXTS: &[&str] = &["mp4", "m4v", "mov", "webm", "mkv", "avi", "3gp", "3g2"];
/// Photos, including the ones Hollow shows as a file card: the HEIF family,
/// TIFF, DNG (and GoPro's raw, a DNG), JPEG XL and Photoshop (PSD, PSB).
pub(crate) const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jfif", "jpe", "jif", "pjpeg", "pjp", "png", "gif", "bmp", "webp", "heic", "heif", "hif", "avif", "tif", "tiff", "dng", "gpr", "jxl", "psd", "psb",
];

/// True for an extension that names a photo or a video.
#[cfg(test)]
pub(crate) fn strips_on_send(ext: &str) -> bool {
    let ext = ext.to_ascii_lowercase();
    VIDEO_EXTS.contains(&ext.as_str()) || IMAGE_EXTS.contains(&ext.as_str()) || RAW_EXTS.contains(&ext.as_str())
}

/// What a file's first bytes say it is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Content {
    Video,
    /// A movie of sound alone (music, a podcast, an audiobook).
    Sound,
    /// A damaged movie whose bytes show no track: its name tells sound from
    /// video.
    Movie,
    Image,
    /// A camera raw, cleaned as the raw of this extension would be.
    Raw(&'static str),
}

/// ISO media brands that only ever hold sound: they decide for a movie whose
/// tracks cannot be read.
pub(crate) const AUDIO_BRANDS: &[&[u8; 4]] = &[b"M4A ", b"M4B ", b"M4P ", b"F4A ", b"F4B "];

/// What a QuickTime movie written without `ftyp` starts with.
pub(crate) const QUICKTIME_FIRST: &[&[u8; 4]] = &[b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"];

/// Boxes that follow an ISO file's `ftyp`.
pub(crate) const AFTER_FTYP: &[&[u8; 4]] = &[
    b"moov", b"mdat", b"meta", b"free", b"skip", b"wide", b"uuid", b"moof", b"mfra", b"pdin", b"sidx", b"styp", b"prft",
    b"emsg", b"meco", b"mpvd", b"udta", b"pnot", b"jumb", b"bloc", b"junk", b"sefd", b"gps ", b"etyp", b"mini",
];

/// Names a movie of sound goes by: they tell a damaged one from a video.
pub(crate) const SOUND_EXTS: &[&str] = &["m4a", "m4b", "m4p", "m4r", "f4a", "f4b", "aac", "3ga"];

/// Track handlers a movie of sound may hold: its sound and chapter titles.
pub(crate) const SOUND_TRACKS: &[&[u8; 4]] = &[b"soun", b"text"];

/// The photo, video or raw format `d` holds, from its signature and enough of
/// the header after it to be that format; None for anything else, which the
/// name then decides. A sender's file under a wrong or missing name, or a name
/// the lists do not hold (.heics, .jfif, .mpo, .qt...), is still cleaned; a
/// text that merely starts with a signature ("MMORPG", "GIF89a", "8BPS") is
/// no photo (HOL-SEC-283).
fn content_of(d: &[u8]) -> Option<Content> {
    let at = |i: usize, m: &[u8]| d.get(i..i + m.len()) == Some(m);
    if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) {
        return matroska_header(d).then_some(Content::Video);
    }
    if at(0, b"RIFF") {
        return if at(8, b"AVI ") && at(12, b"LIST") && at(20, b"hdrl") {
            Some(Content::Video)
        } else if at(8, b"WEBP") && [&b"VP8 "[..], b"VP8L", b"VP8X"].iter().any(|k| at(12, k)) {
            Some(Content::Image)
        } else {
            None
        };
    }
    let image = if at(0, &[0xFF, 0xD8]) {
        jpeg_header(d)
    } else if at(0, b"\x89PNG\r\n\x1a\n") {
        be32(d, 8) == Ok(13) && at(12, b"IHDR")
    } else if at(0, b"GIF87a") || at(0, b"GIF89a") {
        gif_header(d)
    } else if at(0, b"II*\0") || at(0, b"MM\0*") {
        tiff_ifd_in_file(d)
    } else if at(0, b"II+\0") || at(0, b"MM\0+") {
        let le = d[0] == b'I';
        let half = |i: usize| d.get(i..i + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
        let first = d.get(8..16).map(|b| {
            let b: [u8; 8] = b.try_into().unwrap_or_default();
            if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) }
        });
        half(4) == Some(8) && half(6) == Some(0) && first.is_some_and(|o| (16..d.len() as u64).contains(&o))
    } else if at(0, JXL_SIGNATURE) {
        at(16, b"ftyp") && at(20, b"jxl ")
    } else if at(0, b"8BPS") {
        psd_header(d)
    } else {
        false
    };
    if image {
        return Some(Content::Image);
    }
    if at(4, b"ftyp") {
        // A whole `ftyp` (its brands in fours) and a known box after it.
        let size = be32(d, 0).unwrap_or(0) as usize;
        if size < 16 || !size.is_multiple_of(4) || !known_box(d, size, AFTER_FTYP) {
            return None;
        }
        let brand = d.get(8..12);
        return if brand == Some(b"crx ") {
            Some(Content::Raw("cr3"))
        } else if is_heif(d) {
            Some(Content::Image)
        } else {
            Some(movie_kind(d, AUDIO_BRANDS.iter().any(|b| brand == Some(&b[..]))))
        };
    }
    // A QuickTime movie without `ftyp`: a first box that fits the file, then
    // the file's end or a known box.
    if QUICKTIME_FIRST.iter().any(|k| at(4, &k[..])) {
        let fits = match be32(d, 0) {
            Ok(1) => be_sized(d, 8, 8).ok().filter(|n| *n >= 16),
            Ok(n) if n >= 8 => Some(n as u64),
            _ => None,
        };
        return match fits.and_then(|n| usize::try_from(n).ok()).filter(|n| *n <= d.len()) {
            Some(n) if n == d.len() || known_box(d, n, QUICKTIME_FIRST) || known_box(d, n, AFTER_FTYP) => {
                Some(movie_kind(d, false))
            }
            _ => None,
        };
    }
    // Olympus and Panasonic raws are TIFFs under their own magic.
    if [&b"IIRO"[..], b"IIRS", b"MMOR"].iter().any(|m| at(0, m)) && tiff_ifd_in_file(d) {
        return Some(Content::Raw("orf"));
    }
    let maker_raw = (at(0, b"IIU\0") && tiff_ifd_in_file(d))
        || (at(0, b"FUJIFILMCCD-RAW ") && raf_preview(d))
        || (at(0, b"FOVb") && x3f_version(d))
        || (at(0, b"\0MRM") && at(8, b"\0PRD"))
        || (at(0, b"II\x1a\0\0\0HEAPCCDR") && crw_directory(d));
    maker_raw.then_some(Content::Raw("raw"))
}

/// A JPEG's first segment: a marker, then a length the file holds and the
/// next marker after it, or an Exif, JFIF, XMP, ICC or MPF payload a cut
/// file still shows. The payload alone tells a JPEG whose marker bytes are
/// damaged: its walk refuses it, where unclaimed bytes would leave as they
/// are (HOL-SEC-289).
fn jpeg_header(d: &[u8]) -> bool {
    let payload = d.get(6..).unwrap_or_default();
    if [&b"Exif\0"[..], b"JFIF\0", b"JFXX\0", b"http://ns.adobe.com/xap/1.0/\0", b"ICC_PROFILE\0", b"MPF\0"]
        .iter()
        .any(|m| payload.starts_with(m))
    {
        return true;
    }
    let (Some(0xFF), Some(&marker), Ok(len)) = (d.get(2), d.get(3), be16(d, 4)) else { return false };
    (0xC0..=0xFE).contains(&marker) && !(0xD0..=0xD9).contains(&marker) && len >= 2 && d.get(4 + len as usize) == Some(&0xFF)
}

/// A box header at `i` of one of `kinds` whose size fits the file. A movie's
/// `moov` or `mdat` may run past a cut file's end: still a movie, which its
/// walk refuses (HOL-SEC-287); any other kind past the end is no box (a text
/// reading "for free" after an `ftyp`).
fn known_box(d: &[u8], i: usize, kinds: &[&[u8; 4]]) -> bool {
    let Some(kind) = i.checked_add(8).and_then(|end| d.get(end - 4..end)) else { return false };
    if !kinds.iter().any(|k| &k[..] == kind) {
        return false;
    }
    // A size the sum would wrap past is no box that fits.
    let fits = |n: u64| kind == b"moov" || kind == b"mdat" || (i as u64).checked_add(n).is_some_and(|end| end <= d.len() as u64);
    match be32(d, i) {
        Ok(0) => true,
        Ok(1) => be_sized(d, i + 8, 8).is_ok_and(|n| n >= 16 && fits(n)),
        Ok(n) => n >= 8 && fits(u64::from(n)),
        Err(_) => false,
    }
}

/// An EBML header naming its document type, then the Segment.
fn matroska_header(d: &[u8]) -> bool {
    let Ok((EBML_HEADER, body, Some(end))) = element(d, 0, d.len()) else { return false };
    let mut i = body;
    let mut typed = false;
    while i < end {
        let Ok((id, _, Some(next))) = element(d, i, end) else { return false };
        typed |= id == 0x4282;
        i = next;
    }
    typed && element_id(d, end).is_ok_and(|(id, _)| id == SEGMENT)
}

/// A GIF's screen descriptor and colour table, then a whole first block: an
/// image descriptor with its code size, or an extension of a known label.
fn gif_header(d: &[u8]) -> bool {
    let Some(&packed) = d.get(10) else { return false };
    let i = 13 + if packed & 0x80 != 0 { 3 << ((packed & 0x07) + 1) } else { 0 };
    match (d.get(i), d.get(i + 1), d.get(i + 2)) {
        (Some(0x2C), ..) => {
            let Some(&flags) = d.get(i + 9) else { return false };
            let code = i + 10 + if flags & 0x80 != 0 { 3 << ((flags & 0x07) + 1) } else { 0 };
            d.get(code).is_some_and(|c| (2..=8).contains(c))
        }
        (Some(0x21), Some(0xF9), Some(4)) | (Some(0x21), Some(0xFF), Some(11)) | (Some(0x21), Some(0x01), Some(12)) => true,
        (Some(0x21), Some(0xFE), Some(_)) => true,
        _ => false,
    }
}

/// A TIFF-shaped header (TIFF, Olympus, Panasonic) whose first IFD lies in
/// the file.
fn tiff_ifd_in_file(d: &[u8]) -> bool {
    let off = if d.first() == Some(&b'I') { le32(d, 4) } else { be32(d, 4) };
    off.is_ok_and(|o| (8..d.len()).contains(&(o as usize)))
}

/// A Photoshop header: version 1 (PSD) or 2 (PSB), reserved zeros, and a
/// channel count, size, depth and colour mode Photoshop writes.
fn psd_header(d: &[u8]) -> bool {
    let (Ok(version), Ok(channels), Ok(h), Ok(w), Ok(depth), Ok(mode)) =
        (be16(d, 4), be16(d, 12), be32(d, 14), be32(d, 18), be16(d, 22), be16(d, 24))
    else {
        return false;
    };
    let side = if version == 1 { 30_000 } else { 300_000 };
    matches!(version, 1 | 2)
        && d[6..12].iter().all(|b| *b == 0)
        && (1..=56).contains(&channels)
        && (1..=side).contains(&h)
        && (1..=side).contains(&w)
        && matches!(depth, 1 | 8 | 16 | 32)
        && matches!(mode, 0..=4 | 7..=9)
}

/// A Fujifilm RAF header whose preview pointer names a JPEG in the file.
fn raf_preview(d: &[u8]) -> bool {
    let (Ok(at), Ok(len)) = (be32(d, 84), be32(d, 88)) else { return false };
    let at = at as usize;
    at >= 92 && at.checked_add(len as usize).is_some_and(|end| end <= d.len()) && d.get(at..at + 3) == Some(&[0xFF, 0xD8, 0xFF][..])
}

/// A Canon CRW heap whose last word places its directory inside it.
fn crw_directory(d: &[u8]) -> bool {
    let Some(last) = d.len().checked_sub(4) else { return false };
    le32(d, last).is_ok_and(|off| 26usize.checked_add(off as usize).and_then(|dir| dir.checked_add(2)).is_some_and(|end| end <= last))
}

/// A Sigma X3F version: major 2 to 5, minor under 10.
fn x3f_version(d: &[u8]) -> bool {
    match d.get(4..8) {
        Some(v) => (2..=5).contains(&u16::from_le_bytes([v[2], v[3]])) && u16::from_le_bytes([v[0], v[1]]) < 10,
        None => false,
    }
}

/// A movie's tracks decide whether it is sound or a video: the handlers its
/// `moov` names, or in a damaged file whatever handler boxes its bytes still
/// show; with none, a sound brand, else the file's name.
fn movie_kind(d: &[u8], sound_brand: bool) -> Content {
    let handlers = movie_handlers(d).filter(|h| !h.is_empty()).unwrap_or_else(|| handlers_left(d));
    match handlers.is_empty() {
        false if handlers.iter().all(|k| SOUND_TRACKS.contains(&k)) => Content::Sound,
        false => Content::Video,
        true if sound_brand => Content::Sound,
        true => Content::Movie,
    }
}

/// The handler of every track in a movie's `moov`, read from the top-level
/// boxes that parse; None when no whole `moov` names them all.
fn movie_handlers(d: &[u8]) -> Option<Vec<[u8; 4]>> {
    let moov = each_box(d, 0..d.len(), true).map_while(Result::ok).find(|b| &b.kind == b"moov")?;
    let mut out = Vec::new();
    for trak in boxes(d, moov.body..moov.end, false).ok()?.iter().filter(|b| &b.kind == b"trak") {
        let mdia = find(&boxes(d, trak.body..trak.end, false).ok()?, b"mdia")?;
        let hdlr = find(&boxes(d, mdia.body..mdia.end, false).ok()?, b"hdlr")?;
        out.push(d.get(hdlr.body + 8..hdlr.body + 12)?.try_into().ok()?);
    }
    Some(out)
}

/// The track handlers of the `hdlr` boxes a damaged movie's bytes still hold
/// (tag lists' `mdir`, `mdta` and `ID32` aside).
fn handlers_left(d: &[u8]) -> Vec<[u8; 4]> {
    d.windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"hdlr")
        .filter_map(|(i, _)| d.get(i + 12..i + 16)?.try_into().ok())
        .filter(|h: &[u8; 4]| !matches!(h, b"mdir" | b"mdta" | b"ID32"))
        .collect()
}

/// The bytes to send for `data`, a file named with `ext`. Its bytes decide
/// how it is cleaned; the name decides only for bytes no format claims, and
/// picks the maker's clean a camera raw needs.
pub(crate) fn strip_for_send(ext: &str, mut data: Vec<u8>) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    let _took = super::strip_stream::parity::Dispatch::begin(ext, &data);
    let ext = ext.to_ascii_lowercase();
    if RAW_EXTS.contains(&ext.as_str()) {
        return strip_raw(&ext, data);
    }
    match content_of(&data) {
        Some(Content::Video) => {
            strip_video(&mut data)?;
            Ok(data)
        }
        // Under a video's name a movie of sound is cleaned as one, as before.
        Some(Content::Sound) if VIDEO_EXTS.contains(&ext.as_str()) => {
            strip_video(&mut data)?;
            Ok(data)
        }
        Some(Content::Sound) => {
            strip_sound(&mut data)?;
            Ok(data)
        }
        Some(Content::Movie) if SOUND_EXTS.contains(&ext.as_str()) => {
            strip_sound(&mut data)?;
            Ok(data)
        }
        Some(Content::Movie) => {
            strip_video(&mut data)?;
            Ok(data)
        }
        Some(Content::Image) => strip_image(data),
        Some(Content::Raw(as_ext)) => strip_raw(as_ext, data),
        None if VIDEO_EXTS.contains(&ext.as_str()) => {
            strip_video(&mut data)?;
            Ok(data)
        }
        // A movie of sound no format claims is damage (HOL-SEC-287); a raw
        // AAC stream (ADTS) is no movie.
        None if SOUND_EXTS.contains(&ext.as_str()) && ext != "aac" => {
            #[cfg(test)]
            super::strip_stream::parity::took(super::strip_stream::Kind::Refused);
            Err("a sound file this cannot read".into())
        }
        // A bare JPEG XL codestream has nowhere to keep metadata. Under any
        // other photo's name those bytes are damage, and refused.
        None if ext == "jxl" && data.starts_with(&[0xFF, 0x0A]) => Ok(data),
        None if IMAGE_EXTS.contains(&ext.as_str()) => strip_image(data),
        None => {
            #[cfg(test)]
            super::strip_stream::parity::took(super::strip_stream::Kind::Plain);
            Ok(data)
        }
    }
}

/// Reads a file the user is sending and strips it by what its bytes are. The
/// error is the one the sender reads.
pub(crate) fn read_for_send(path: &Path) -> Result<Vec<u8>, String> {
    let data = super::at_rest::read_all(path).map_err(|e| format!("Failed to read file: {e}"))?;
    let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    strip_for_send(&ext, data).map_err(|e| {
        hollow_log!("[HOLLOW-FILE] metadata strip refused {}: {e}", crate::log::redact_file(path));
        REFUSED.to_string()
    })
}

/// A video, told apart by its bytes: the name is only the sender's label.
pub(crate) fn strip_video(d: &mut [u8]) -> Result<(), String> {
    #[cfg(test)]
    super::strip_stream::parity::movie(d);
    if d.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        strip_matroska(d)
    } else if d.len() >= 12 && &d[0..4] == b"RIFF" && &d[8..12] == b"AVI " {
        strip_avi(d)
    } else {
        strip_isobmff_video(d)
    }
}

/// A still or animated image, told apart by its bytes.
pub(crate) fn strip_image(data: Vec<u8>) -> Result<Vec<u8>, String> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        strip_jpeg(&data)
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        strip_png(&data)
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        strip_webp(&data)
    } else if data.starts_with(b"GIF8") {
        super::image_convert::strip_gif_metadata(&data)
    } else if data.starts_with(b"BM") {
        // A bitmap has nowhere to keep a location.
        Ok(data)
    } else if is_heif(&data) {
        let mut data = data;
        strip_heif(&mut data)?;
        Ok(data)
    } else if [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"].iter().any(|m| data.starts_with(*m)) {
        let mut data = data;
        strip_tiff(&mut data)?;
        Ok(data)
    } else if data.starts_with(JXL_SIGNATURE) {
        strip_jxl(&data)
    } else if data.starts_with(b"8BPS") {
        strip_psd(&data)
    } else {
        Err("not an image format this can clean".into())
    }
}

// ── byte helpers ────────────────────────────────────────────────────────────

/// The `n` bytes at `i`, where `i` may be an offset the file chose.
fn bytes_at(d: &[u8], i: usize, n: usize) -> Result<&[u8], String> {
    i.checked_add(n).and_then(|end| d.get(i..end)).ok_or_else(|| "truncated".into())
}

fn be16(d: &[u8], i: usize) -> Result<u16, String> {
    bytes_at(d, i, 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn be32(d: &[u8], i: usize) -> Result<u32, String> {
    bytes_at(d, i, 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn le32(d: &[u8], i: usize) -> Result<u32, String> {
    bytes_at(d, i, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// A big-endian unsigned field of 0, 4 or 8 bytes, as `iloc` sizes them.
fn be_sized(d: &[u8], i: usize, n: usize) -> Result<u64, String> {
    Ok(bytes_at(d, i, n)?.iter().fold(0u64, |v, x| (v << 8) | *x as u64))
}

fn zero(d: &mut [u8], r: Range<usize>) -> Result<(), String> {
    d.get_mut(r).ok_or("range outside the file")?.fill(0);
    Ok(())
}

// ── ISO base media (mp4, mov, m4v, HEIF) ────────────────────────────────────

#[derive(Clone, Copy)]
struct Bx {
    start: usize,
    /// End of the size, type and large-size fields.
    fields: usize,
    /// Start of the payload, past a `uuid` box's user type.
    body: usize,
    end: usize,
    kind: [u8; 4],
}

/// The boxes laid end to end in a range, 13 bytes each: a box takes at least
/// 8 bytes of the file, and a whole `Bx` apiece made the list five times the
/// file (HOL-SEC-303). A box ends where the next one starts.
struct Boxes {
    starts: Vec<u64>,
    kinds: Vec<[u8; 4]>,
    /// Header length: 8, or 16 with a 64-bit size.
    heads: Vec<u8>,
    end: usize,
}

impl Boxes {
    fn get(&self, k: usize) -> Option<Bx> {
        let start = *self.starts.get(k)? as usize;
        let end = self.starts.get(k + 1).map_or(self.end, |s| *s as usize);
        let fields = start + *self.heads.get(k)? as usize;
        let kind = *self.kinds.get(k)?;
        let body = fields + if &kind == b"uuid" { 16 } else { 0 };
        Some(Bx { start, fields, body, end, kind })
    }

    fn iter(&self) -> impl Iterator<Item = Bx> + '_ {
        (0..self.starts.len()).filter_map(|k| self.get(k))
    }
}

/// The box that starts at `i` in a range ending at `end`, or None where the
/// range ends.
fn next_box(d: &[u8], i: usize, end: usize, top: bool) -> Result<Option<Bx>, String> {
    if i >= end {
        return Ok(None);
    }
    let left = end - i;
    if left < 8 {
        // Some writers pad the file's tail with a few zero bytes.
        if top && d[i..end].iter().all(|b| *b == 0) {
            return Ok(None);
        }
        return Err("truncated box header".into());
    }
    let kind: [u8; 4] = [d[i + 4], d[i + 5], d[i + 6], d[i + 7]];
    let (size, fields) = match be32(d, i)? {
        0 => (left as u64, 8),
        1 => (be_sized(d, i + 8, 8)?, 16),
        s => (s as u64, 8),
    };
    let body = fields + if &kind == b"uuid" { 16 } else { 0 };
    if size < body as u64 || size > left as u64 {
        return Err(format!("box {} overruns its parent", String::from_utf8_lossy(&kind)));
    }
    Ok(Some(Bx { start: i, fields: i + fields, body: i + body, end: i + size as usize, kind }))
}

/// The boxes laid end to end in `range`, read one at a time and never held.
fn each_box(d: &[u8], range: Range<usize>, top: bool) -> impl Iterator<Item = Result<Bx, String>> + '_ {
    let mut at = Some(range.start);
    std::iter::from_fn(move || match next_box(d, at.take()?, range.end, top) {
        Ok(Some(b)) => {
            at = Some(b.end);
            Some(Ok(b))
        }
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    })
}

fn boxes(d: &[u8], range: Range<usize>, top: bool) -> Result<Boxes, String> {
    // Counted first, so the lists take exactly the room they hold.
    let mut n = 0;
    for b in each_box(d, range.clone(), top) {
        b?;
        n += 1;
    }
    let mut list = Boxes {
        starts: Vec::with_capacity(n),
        kinds: Vec::with_capacity(n),
        heads: Vec::with_capacity(n),
        end: range.start,
    };
    for b in each_box(d, range, top) {
        let b = b?;
        list.starts.push(b.start as u64);
        list.heads.push((b.fields - b.start) as u8);
        list.kinds.push(b.kind);
        list.end = b.end;
    }
    Ok(list)
}

fn find(list: &Boxes, kind: &[u8; 4]) -> Option<Bx> {
    list.iter().find(|b| &b.kind == kind)
}

/// Turns a box into `free` padding of the same size.
fn to_free(d: &mut [u8], b: &Bx) {
    d[b.start + 4..b.start + 8].copy_from_slice(b"free");
    d[b.fields..b.end].fill(0);
}

/// Zeroes the creation and modification times of an `mvhd`, `tkhd` or `mdhd`.
fn zero_times(d: &mut [u8], b: &Bx) -> Result<(), String> {
    let version = *d.get(b.body).ok_or("empty header box")?;
    let span = if version == 1 { 16 } else { 8 };
    if b.body + 4 + span > b.end {
        return Err("header box too short".into());
    }
    zero(d, b.body + 4..b.body + 4 + span)
}

/// How many bytes one file's strip may still zero. Honest metadata samples
/// and extents never overlap, so they cover the file at most once; ones laid
/// over each other could ask for terabytes (HOL-SEC-269). Twice the file is
/// the slack an odd but honest file gets.
struct Budget(u64);

impl Budget {
    fn for_file(len: usize) -> Self {
        Budget(2 * len as u64 + 4096)
    }

    fn charge(&mut self, r: &Range<usize>) -> Result<(), String> {
        self.0 = self.0.checked_sub(r.len() as u64).ok_or("the metadata to remove overlaps itself")?;
        Ok(())
    }
}

/// How an Insta360 file ends: a trailer of records (GPS, serial number,
/// firmware) after the last box, which no walk here reads.
const INSTA360_TRAILER: &[u8] = b"8db42d694ccc418790edff439fe026bf";

fn strip_isobmff_video(d: &mut [u8]) -> Result<(), String> {
    if d.ends_with(INSTA360_TRAILER) {
        return Err("an Insta360 trailer this cannot clean".into());
    }
    strip_movie(d, &mut Budget::for_file(d.len()))
}

/// Strips a movie of sound of where and when it was recorded and on what:
/// `©xyz` and 3GPP `loci` user data, in QuickTime's key list (`mdta`) the
/// location, date, make and model keys, the date boxes of [`SOUND_DATES`], an
/// XMP packet, a producer's wall clock (`prft`), and the times of its movie,
/// track and media headers, as a video's walk zeroes them. Its iTunes tags
/// (title, artist, cover, a song's year) stay as 0.14 sent them. A walk that
/// fails refuses the file: past the failure it cannot tell what is left
/// (HOL-SEC-287). A recording cut short in its `mdat` keeps its bytes but its
/// dates only while it names no place.
pub(crate) fn strip_sound(d: &mut [u8]) -> Result<(), String> {
    #[cfg(test)]
    super::strip_stream::parity::sound(d);
    let (found, dated, cut_short) = sound_places(d)?;
    if cut_short && !found.is_empty() {
        return Err("a recording cut short names a place".into());
    }
    for b in found {
        if &b.kind == b"meta" {
            strip_capture_keys(d, &b)?;
        } else {
            to_free(d, &b);
        }
    }
    for b in dated {
        if time_header(&b.kind) {
            zero_times(d, &b)?;
        } else {
            to_free(d, &b);
        }
    }
    if names_a_place(d) {
        return Err("a location where the sound clean does not look".into());
    }
    Ok(())
}

/// The boxes a movie of sound names a place in.
pub(crate) const SOUND_PLACES: &[&[u8; 4]] = &[b"\xA9xyz", b"loci"];

/// The user data boxes a movie of sound names its recording date in:
/// QuickTime's `©day` and `date`, 3GPP's `yrrc`. A song's year is another
/// `©day`, inside its iTunes tags (`ilst`), and stays.
pub(crate) const SOUND_DATES: &[&[u8; 4]] = &[b"\xA9day", b"date", b"yrrc"];

/// Whether a box is a header that keeps its times beside fields a player needs.
pub(crate) fn time_header(kind: &[u8; 4]) -> bool {
    matches!(kind, b"mvhd" | b"tkhd" | b"mdhd")
}

/// Whether a box holds an XMP packet, which names dates and places. A sound's
/// walk frees no other `uuid`: Smooth Streaming (PIFF) keeps the licence data
/// a player needs for a protected file in one, in `moov`.
fn xmp_box(d: &[u8], b: &Bx) -> bool {
    &b.kind == b"uuid" && d.get(b.fields..b.body) == Some(&XMP_UUID[..])
}

/// The `©xyz` and `loci` boxes and the `mdta` key lists of a movie of sound;
/// its `mvhd`, `tkhd` and `mdhd` headers where `strip_moov` zeroes a video's
/// times and the boxes freed for the date they hold; all read before any is
/// changed, and whether its last box is an `mdat` cut short (a recording
/// stopped mid-write): the walk never reads a sound's samples, so it is still
/// whole.
fn sound_places(d: &[u8]) -> Result<(Vec<Bx>, Vec<Bx>, bool), String> {
    let (top, cut_short) = match boxes(d, 0..d.len(), true) {
        Ok(top) => (top, false),
        Err(e) => {
            let at = each_box(d, 0..d.len(), true).map_while(Result::ok).last().map_or(0, |b| b.end);
            if !cut_mdat(d, at) {
                return Err(e);
            }
            // Only a movie walked before the cut proves the rest is samples.
            let top = boxes(d, 0..at, true)?;
            if find(&top, b"moov").is_none() {
                return Err(e);
            }
            (top, true)
        }
    };
    let mut found = Vec::new();
    let mut dated: Vec<Bx> = top.iter().filter(|b| &b.kind == b"prft" || xmp_box(d, b)).collect();
    // User data at the top level too, which a video's walk frees.
    let mut holders: Vec<Bx> = top.iter().filter(|b| user_data(&b.kind)).collect();
    for moov in top.iter().filter(|b| &b.kind == b"moov") {
        let kids = boxes(d, moov.body..moov.end, false)?;
        holders.extend(kids.iter().filter(|b| user_data(&b.kind)));
        dated.extend(kids.iter().filter(|b| &b.kind == b"mvhd" || xmp_box(d, b)));
        for trak in kids.iter().filter(|b| &b.kind == b"trak") {
            let tkids = boxes(d, trak.body..trak.end, false)?;
            holders.extend(tkids.iter().filter(|b| user_data(&b.kind)));
            dated.extend(tkids.iter().filter(|b| &b.kind == b"tkhd" || xmp_box(d, b)));
            if let Some(mdia) = find(&tkids, b"mdia") {
                dated.extend(find(&boxes(d, mdia.body..mdia.end, false)?, b"mdhd"));
            }
        }
    }
    for h in holders {
        if &h.kind == b"meta" {
            if recorder_keys(d, &h)?.is_some() {
                found.push(h);
            }
            continue;
        }
        // `top`: QuickTime ends a `udta` with a 32-bit zero.
        for k in boxes(d, h.body..h.end, true)?.iter() {
            match &k.kind {
                kind if SOUND_PLACES.contains(&kind) => found.push(k),
                kind if SOUND_DATES.contains(&kind) => dated.push(k),
                b"meta" if recorder_keys(d, &k)?.is_some() => found.push(k),
                _ => {}
            }
        }
    }
    Ok((found, dated, cut_short))
}

/// Whether the box at `at` is an `mdat` whose size runs past the file's end.
fn cut_mdat(d: &[u8], at: usize) -> bool {
    let size = match be32(d, at) {
        Ok(1) => be_sized(d, at + 8, 8),
        Ok(s) => Ok(s as u64),
        Err(e) => Err(e),
    };
    d.get(at + 4..at + 8) == Some(b"mdat") && size.is_ok_and(|s| s > (d.len() - at) as u64)
}

/// The keys that name a date whole, in any letter case.
pub(crate) const DATE_KEYS: &[&[u8]] = &[b"creation_time", b"date"];
/// How every maker's creation date key ends, Apple's included.
pub(crate) const DATE_KEY_ENDING: &[u8; 12] = b"creationdate";

/// A key a recorder writes about the capture rather than the recording. ffmpeg
/// can put a song's own tags in such a list, where its `date` reads the same
/// and goes.
fn capture_key(name: &[u8]) -> bool {
    let apple = name.strip_prefix(b"com.apple.quicktime.").unwrap_or(b"");
    location_key(name)
        || [&b"make"[..], b"model"].contains(&apple)
        || DATE_KEYS.iter().any(|k| name.eq_ignore_ascii_case(k))
        || name.last_chunk().is_some_and(|end: &[u8; 12]| end.eq_ignore_ascii_case(DATE_KEY_ENDING))
}

fn location_key(name: &[u8]) -> bool {
    name.windows(8).any(|w| w == b"location")
}

/// Blanks the capture keys of an `mdta` key list and frees their values.
fn strip_capture_keys(d: &mut [u8], m: &Bx) -> Result<(), String> {
    let kids = recorder_keys(d, m)?.ok_or("no key list")?;
    let keys = find(&kids, b"keys").ok_or("no keys")?;
    // A second key or value list would go unread (e16-sound review).
    if [b"keys", b"ilst"].iter().any(|k| kids.iter().filter(|b| &b.kind == *k).count() > 1) {
        return Err("a key list with two key or value lists".into());
    }
    let count = be32(d, keys.body + 4)?;
    let mut gone = Vec::new();
    let mut at = keys.body + 8;
    for index in 1..=count {
        let size = be32(d, at)? as usize;
        let end = at.checked_add(size).filter(|e| size >= 8 && *e <= keys.end).ok_or("a key overruns its list")?;
        if capture_key(&d[at + 8..end]) {
            d[at + 8..end].fill(0);
            gone.push(index);
        }
        at = end;
    }
    // Blanked names whose values cannot be found, or a value naming no key,
    // would leave a value the walk cannot place.
    let Some(ilst) = find(&kids, b"ilst") else {
        return if gone.is_empty() { Ok(()) } else { Err("capture keys without their values".into()) };
    };
    for item in boxes(d, ilst.body..ilst.end, false)?.iter() {
        let index = u32::from_be_bytes(item.kind);
        if !(1..=count).contains(&index) {
            return Err("a value naming no key".into());
        }
        if gone.contains(&index) {
            to_free(d, &item);
        }
    }
    Ok(())
}

/// The children of a `meta` holding QuickTime's key list (`mdta`), laid out
/// as ISO or as QuickTime writes it; iTunes tags (`mdir`) are no recorder's.
/// An error when no layout parses to a handler: what it holds is unknown
/// (a size of 0 lets either layout parse whatever follows).
fn recorder_keys(d: &[u8], m: &Bx) -> Result<Option<Boxes>, String> {
    let mut known = false;
    for from in [m.body + 4, m.body] {
        let Ok(kids) = boxes(d, from.min(m.end)..m.end, false) else { continue };
        let Some(hdlr) = find(&kids, b"hdlr") else { continue };
        if d.get(hdlr.body + 8..hdlr.body + 12) == Some(b"mdta") {
            return Ok(Some(kids));
        }
        known = true;
    }
    if known { Ok(None) } else { Err("a meta box without a readable handler".into()) }
}

/// Whether a movie of sound still names a place anywhere in its bytes:
/// Apple's ISO 6709 key, a `©xyz` or `loci` box header, or a key list entry
/// (`mdta`) naming a location. A second guard behind the walk, never in its
/// place.
fn names_a_place(d: &[u8]) -> bool {
    const APPLE_LOCATION: &[u8] = b"com.apple.quicktime.location";
    d.windows(APPLE_LOCATION.len()).any(|w| w == APPLE_LOCATION) || d.windows(8).enumerate().any(|(i, w)| {
        let size = u32::from_be_bytes([w[0], w[1], w[2], w[3]]) as usize;
        let kind: &[u8] = &w[4..];
        match kind {
            b"\xA9xyz" => (12..=256).contains(&size),
            b"loci" => (12..=0x1_0000).contains(&size),
            b"mdta" => (9..=256).contains(&size) && d.get(i + 8..i + size).is_some_and(location_key),
            _ => false,
        }
    })
}

/// Strips a movie laid out from the start of `d`, a whole file or a motion
/// photo's clip, charging what it zeroes to the file's `budget`.
fn strip_movie(d: &mut [u8], budget: &mut Budget) -> Result<(), String> {
    let top = boxes(d, 0..d.len(), true)?;
    // A fragmented file keeps most samples in `moof` runs, which
    // `strip_fragments` walks for the timed-metadata tracks.
    let fragmented = find(&top, b"moof").is_some();
    let meta = fragment_tracks(d, &top)?;
    let mut saw_moov = false;
    for b in top.iter() {
        match &b.kind {
            b"moov" => {
                saw_moov = true;
                strip_moov(d, &b, fragmented, budget)?;
            }
            // Samsung's `sefd` (SEF) holds the capture time, the network's
            // country code, a hash of the original path and embedded media;
            // only padding says nothing (HOL-SEC-309). A clip in a movie
            // plays nowhere (HOL-SEC-310). A live encoder's `prft` holds the
            // wall clock of each fragment.
            b"uuid" | b"gps " | b"sefd" | b"mpvd" | b"prft" => to_free(d, &b),
            k if user_data(k) => free_meta(d, &b, budget)?,
            _ => {}
        }
    }
    strip_fragments(d, &top, &meta, budget)?;
    if saw_moov { Ok(()) } else { Err("no movie box".into()) }
}

/// A track a fragmented movie's `moof` runs may name.
#[derive(Clone, Copy)]
struct FragmentTrack {
    id: u32,
    /// The `trex` default sample size, when a whole `trex` gives one.
    size: Option<u32>,
    /// Timed metadata, where cameras keep a GPS trace.
    meta: bool,
}

/// A fragmented movie's tracks, sorted by id, each id once: a `trex` or track
/// fragment finds its track in one lookup, where a scan of every track cost
/// tracks times fragments.
struct FragmentTracks(Vec<FragmentTrack>);

impl FragmentTracks {
    fn get(&self, id: u32) -> Option<FragmentTrack> {
        self.0.binary_search_by_key(&id, |t| t.id).ok().map(|k| self.0[k])
    }

    fn any_meta(&self) -> bool {
        self.0.iter().any(|t| t.meta)
    }
}

/// Reads, before anything is zeroed, which tracks of a fragmented movie are
/// timed metadata and the `trex` defaults that place their `moof` runs, which
/// 0.14 sent as they were, GPS trace included (HOL-SEC-305). A movie without
/// fragments, or without such a track, reads nothing 0.14 did not.
fn fragment_tracks(d: &[u8], top: &Boxes) -> Result<FragmentTracks, String> {
    let none = FragmentTracks(Vec::new());
    let (Some(moov), true) = (find(top, b"moov"), find(top, b"moof").is_some()) else { return Ok(none) };
    let kids = boxes(d, moov.body..moov.end, false)?;
    let mut tracks = Vec::with_capacity(kids.iter().filter(|b| &b.kind == b"trak").count());
    for trak in kids.iter().filter(|b| &b.kind == b"trak") {
        let tk = boxes(d, trak.body..trak.end, false)?;
        let meta = match find(&tk, b"mdia") {
            Some(mdia) => {
                let mk = boxes(d, mdia.body..mdia.end, false)?;
                gps_track(find(&mk, b"hdlr").and_then(|h| d.get(h.body + 8..h.body + 12)))
            }
            None => false,
        };
        let id = find(&tk, b"tkhd").and_then(|t| {
            let at = t.body + if *d.get(t.body)? == 1 { 20 } else { 12 };
            if at + 4 > t.end { None } else { be32(d, at).ok() }
        });
        match id {
            Some(id) => tracks.push(FragmentTrack { id, size: None, meta }),
            // Its runs could not be told from another track's.
            None if meta => return Err("timed metadata track without an id".into()),
            None => {}
        }
    }
    if !tracks.iter().any(|t| t.meta) {
        return Ok(none);
    }
    tracks.sort_unstable_by_key(|t| t.id);
    // Two tracks giving one id: its runs are timed metadata if either is.
    tracks.dedup_by(|later, kept| {
        let same = later.id == kept.id;
        kept.meta |= same && later.meta;
        same
    });
    // A `trex` cut short, or an `mvex` that does not parse, gives no default:
    // only a run that needs one refuses the file (`fragment_runs`).
    if let Some(Ok(mvex)) = find(&kids, b"mvex").map(|m| boxes(d, m.body..m.end, false)) {
        for trex in mvex.iter().filter(|b| &b.kind == b"trex" && b.body + 24 <= b.end) {
            let id = be32(d, trex.body + 4)?;
            if let Ok(k) = tracks.binary_search_by_key(&id, |t| t.id) {
                tracks[k].size = Some(be32(d, trex.body + 16)?);
            }
        }
    }
    Ok(FragmentTracks(tracks))
}

/// Zeroes the data every `moof` gives a timed-metadata track (HOL-SEC-305).
/// Each `moof` is read from a copy, so zeroing cannot change what a later
/// fragment of it says.
fn strip_fragments(d: &mut [u8], top: &Boxes, tracks: &FragmentTracks, budget: &mut Budget) -> Result<(), String> {
    if !tracks.any_meta() {
        return Ok(());
    }
    for moof in top.iter().filter(|b| &b.kind == b"moof") {
        let m = d.get(moof.start..moof.end).ok_or("moof past the file")?.to_vec();
        fragment_runs(&m, moof.start, moof.body - moof.start, tracks, |r| {
            budget.charge(&r)?;
            zero(d, r)
        })?;
    }
    Ok(())
}

/// Hands `each` the file range of every run a timed-metadata track has in one
/// `moof` as soon as the run is placed. The `moof` is `m` (its bytes, starting
/// at `at` in the file, its children from `head`). A run's samples lie end to
/// end, so a run is one range; holding them took more than the file.
fn fragment_runs(
    m: &[u8],
    at: usize,
    head: usize,
    tracks: &FragmentTracks,
    mut each: impl FnMut(Range<usize>) -> Result<(), String>,
) -> Result<(), String> {
    // Where the previous track fragment's data ended, if it can be known.
    let mut prev_end = Some(at as u64);
    for traf in each_box(m, head..m.len(), false) {
        let traf = traf?;
        if &traf.kind != b"traf" {
            continue;
        }
        let mut tfhd = None;
        for b in each_box(m, traf.body..traf.end, false) {
            let b = b?;
            if tfhd.is_none() && &b.kind == b"tfhd" {
                tfhd = Some(b);
            }
        }
        let tfhd = tfhd.ok_or("track fragment without tfhd")?;
        if tfhd.body + 8 > tfhd.end {
            return Err("tfhd too short".into());
        }
        let flags = be32(m, tfhd.body)? & 0x00FF_FFFF;
        let id = be32(m, tfhd.body + 4)?;
        let mut p = tfhd.body + 8;
        let mut field = |n: usize| -> Result<u64, String> {
            if p + n > tfhd.end {
                return Err("tfhd too short".into());
            }
            p += n;
            be_sized(m, p - n, n)
        };
        let base_offset = if flags & 0x01 != 0 { Some(field(8)?) } else { None };
        if flags & 0x02 != 0 {
            field(4)?;
        }
        if flags & 0x08 != 0 {
            field(4)?;
        }
        let tfhd_size = if flags & 0x10 != 0 { Some(field(4)?) } else { None };
        let (trex_size, meta) = tracks.get(id).map_or((None, false), |t| (t.size, t.meta));
        let base = match base_offset {
            Some(b) => Some(b),
            None if flags & 0x02_0000 != 0 => Some(at as u64),
            None => prev_end,
        };
        let mut next = base;
        for trun in each_box(m, traf.body..traf.end, false) {
            let trun = trun?;
            if &trun.kind != b"trun" {
                continue;
            }
            if trun.body + 8 > trun.end {
                return Err("trun too short".into());
            }
            let tflags = be32(m, trun.body)? & 0x00FF_FFFF;
            let count = be32(m, trun.body + 4)? as usize;
            let mut q = trun.body + 8;
            let offset = if tflags & 0x001 != 0 { Some(i64::from(be32(m, q)? as i32)) } else { None };
            q += 4 * (tflags & 0x001) as usize + if tflags & 0x004 != 0 { 4 } else { 0 };
            let record = 4 * (tflags & 0xF00).count_ones() as usize;
            if q > trun.end || (record > 0 && count > (trun.end - q) / record) {
                return Err("trun longer than its box".into());
            }
            let start = match offset {
                Some(off) => base.and_then(|b| b.checked_add_signed(off)),
                None => next,
            };
            let total = if tflags & 0x200 != 0 {
                // The size follows the duration when a record has both.
                let size_at = q + if tflags & 0x100 != 0 { 4 } else { 0 };
                let mut sum = 0u64;
                for k in 0..count {
                    sum = sum.checked_add(u64::from(be32(m, size_at + k * record)?)).ok_or("run past the file")?;
                }
                Some(sum)
            } else {
                tfhd_size.or(trex_size.map(u64::from)).map(|s| (count as u64).saturating_mul(s))
            };
            next = start.zip(total).and_then(|(s, t)| s.checked_add(t));
            if meta {
                let (s, e) = start.zip(next).ok_or("timed metadata run whose place is unknown")?;
                let (s, e) = usize::try_from(s).ok().zip(usize::try_from(e).ok()).ok_or("run past the file")?;
                each(s..e)?;
            }
        }
        prev_end = next;
    }
    Ok(())
}

fn strip_moov(d: &mut [u8], moov: &Bx, fragmented: bool, budget: &mut Budget) -> Result<(), String> {
    for b in boxes(d, moov.body..moov.end, false)?.iter() {
        match &b.kind {
            b"mvhd" => zero_times(d, &b)?,
            b"trak" => strip_trak(d, &b, fragmented, budget)?,
            // A dashcam's `gps ` box holds its GPS log or an index to it
            // (HOL-SEC-306).
            b"uuid" | b"gps " | b"sefd" => to_free(d, &b),
            k if user_data(k) => free_meta(d, &b, budget)?,
            _ => {}
        }
    }
    Ok(())
}

/// A movie's user data (`udta`), item list (`meta`) or additional item lists
/// (`meco`): what a video plays never reads them.
fn user_data(kind: &[u8; 4]) -> bool {
    matches!(kind, b"udta" | b"meta" | b"meco")
}

/// Frees a movie's `udta`, `meta` or `meco` box, first zeroing the Exif and
/// XMP items that it, or a `meta` directly inside it, names: they may lie in
/// `mdat`, where freeing only the item list left them (HOL-SEC-310). A box
/// naming an item list (`iinf`) this does not read refuses the file.
fn free_meta(d: &mut [u8], b: &Bx, budget: &mut Budget) -> Result<(), String> {
    let lists = d[b.start..b.end].windows(4).filter(|w| w == b"iinf").count();
    let mut read = 0;
    if &b.kind == b"meta" {
        read += strip_meta_items(d, b, budget)?;
    } else if let Ok(kids) = boxes(d, b.body..b.end, true) {
        // `top`: QuickTime ends a `udta` with a 32-bit zero.
        for m in kids.iter().filter(|m| &m.kind == b"meta") {
            read += strip_meta_items(d, &m, budget)?;
        }
    }
    if lists > read {
        return Err("an item list the movie walk does not read".into());
    }
    to_free(d, b);
    Ok(())
}

/// Zeroes the items of a `meta` read as ISO writes it (version and flags
/// first) or as QuickTime does (boxes at once), and counts the item lists it
/// read: 0 when neither layout parses to one.
fn strip_meta_items(d: &mut [u8], m: &Bx, budget: &mut Budget) -> Result<usize, String> {
    for from in [m.body + 4, m.body] {
        if let Ok(kids) = boxes(d, from.min(m.end)..m.end, false)
            && find(&kids, b"iinf").is_some()
        {
            strip_items(d, &kids, budget, true)?;
            return Ok(1);
        }
    }
    Ok(0)
}

fn strip_trak(d: &mut [u8], trak: &Bx, fragmented: bool, budget: &mut Budget) -> Result<(), String> {
    let kids = boxes(d, trak.body..trak.end, false)?;
    if let Some(mdia) = find(&kids, b"mdia") {
        let mkids = boxes(d, mdia.body..mdia.end, false)?;
        let handler = find(&mkids, b"hdlr").and_then(|h| d.get(h.body + 8..h.body + 12));
        // A timed-metadata track is where action cameras and phones keep a GPS
        // trace: its samples go, and the whole track unless `moof` runs name
        // it. A fragmented file may still list samples in the track's own
        // tables, as ffmpeg's first fragment does (HOL-SEC-305).
        if gps_track(handler) {
            if !fragmented || lists_samples(d, &mkids)? {
                sample_tables(d, &mkids)?.walk(d.len(), |r| {
                    budget.charge(&r)?;
                    zero(d, r)
                })?;
            }
            if !fragmented {
                for b in kids.iter().chain(mkids.iter()).filter(|b| user_data(&b.kind)) {
                    free_meta(d, &b, budget)?;
                }
                to_free(d, trak);
                return Ok(());
            }
        }
        if let Some(mdhd) = find(&mkids, b"mdhd") {
            zero_times(d, &mdhd)?;
        }
        for b in mkids.iter() {
            if user_data(&b.kind) {
                free_meta(d, &b, budget)?;
            }
        }
    }
    for b in kids.iter() {
        match &b.kind {
            b"tkhd" => zero_times(d, &b)?,
            b"uuid" => to_free(d, &b),
            k if user_data(k) => free_meta(d, &b, budget)?,
            _ => {}
        }
    }
    Ok(())
}

/// Whether a track's handler marks timed metadata, where cameras keep a GPS
/// trace: `meta`, or Google's camera motion `camm` (HOL-SEC-306).
fn gps_track(handler: Option<&[u8]>) -> bool {
    matches!(handler, Some(b"meta") | Some(b"camm"))
}

/// Whether a track has sample tables at all: a fragmented movie's track may
/// keep every sample in `moof` runs and have none.
fn lists_samples(d: &[u8], mdia_kids: &Boxes) -> Result<bool, String> {
    let Some(minf) = find(mdia_kids, b"minf") else { return Ok(false) };
    Ok(find(&boxes(d, minf.body..minf.end, false)?, b"stbl").is_some())
}

/// A track's chunk offsets, as wide as the file wrote them.
enum Offsets {
    Short(Vec<u32>),
    Long(Vec<u64>),
}

impl Offsets {
    fn len(&self) -> usize {
        match self {
            Offsets::Short(v) => v.len(),
            Offsets::Long(v) => v.len(),
        }
    }

    fn get(&self, k: usize) -> Option<u64> {
        match self {
            Offsets::Short(v) => v.get(k).map(|o| u64::from(*o)),
            Offsets::Long(v) => v.get(k).copied(),
        }
    }
}

/// A track's sample tables, read out of the file before its samples are
/// zeroed. Each entry is held at the width the file gave it.
struct SampleTables {
    /// Each sample's size; empty when `fixed` gives every one of `count`.
    sizes: Vec<u32>,
    fixed: u32,
    count: usize,
    runs: Vec<(u32, u32)>,
    offsets: Offsets,
}

/// Checks that `n` entries of `width` bytes from `from` lie inside the table's
/// own box. A count reaching further read other boxes' bytes again for every
/// track, and held them as entries (HOL-SEC-302).
fn table_fits(b: &Bx, from: usize, width: usize, n: usize) -> Result<(), String> {
    if n > b.end.saturating_sub(from) / width {
        return Err(format!("{} table runs past its box", String::from_utf8_lossy(&b.kind)));
    }
    Ok(())
}

/// Where a track's samples sit in the file, from its sample tables.
fn sample_tables(d: &[u8], mdia_kids: &Boxes) -> Result<SampleTables, String> {
    let minf = find(mdia_kids, b"minf").ok_or("track without minf")?;
    let minf_kids = boxes(d, minf.body..minf.end, false)?;
    let stbl = find(&minf_kids, b"stbl").ok_or("track without stbl")?;
    let st = boxes(d, stbl.body..stbl.end, false)?;

    let stsz = find(&st, b"stsz").ok_or("track without stsz")?;
    let fixed = be32(d, stsz.body + 4)?;
    let count = be32(d, stsz.body + 8)? as usize;
    if count > d.len() {
        return Err("sample count past the file".into());
    }
    // A fixed size names up to one sample per byte of the file, so it is
    // never spread into a list (HOL-SEC-302).
    let mut sizes = Vec::new();
    if fixed == 0 {
        table_fits(&stsz, stsz.body + 12, 4, count)?;
        sizes.reserve_exact(count);
        for k in 0..count {
            sizes.push(be32(d, stsz.body + 12 + 4 * k)?);
        }
    }

    let stsc = find(&st, b"stsc").ok_or("track without stsc")?;
    let n = be32(d, stsc.body + 4)? as usize;
    if n > d.len() {
        return Err("chunk runs past the file".into());
    }
    table_fits(&stsc, stsc.body + 8, 12, n)?;
    let mut runs = Vec::with_capacity(n);
    for k in 0..n {
        runs.push((be32(d, stsc.body + 8 + 12 * k)?, be32(d, stsc.body + 12 + 12 * k)?));
    }

    let offsets = if let Some(co) = find(&st, b"stco") {
        let n = be32(d, co.body + 4)? as usize;
        if n > d.len() {
            return Err("chunk count past the file".into());
        }
        table_fits(&co, co.body + 8, 4, n)?;
        let mut v = Vec::with_capacity(n);
        for k in 0..n {
            v.push(be32(d, co.body + 8 + 4 * k)?);
        }
        Offsets::Short(v)
    } else {
        let co = find(&st, b"co64").ok_or("track without chunk offsets")?;
        let n = be32(d, co.body + 4)? as usize;
        if n > d.len() {
            return Err("chunk count past the file".into());
        }
        table_fits(&co, co.body + 8, 8, n)?;
        let mut v = Vec::with_capacity(n);
        for k in 0..n {
            v.push(be_sized(d, co.body + 8 + 8 * k, 8)?);
        }
        Offsets::Long(v)
    };
    Ok(SampleTables { sizes, fixed, count, runs, offsets })
}

impl SampleTables {
    /// Hands `each` the place of every sample in a file of `len` bytes, one at
    /// a time: holding them took a range per sample (HOL-SEC-302).
    fn walk(&self, len: usize, mut each: impl FnMut(Range<usize>) -> Result<(), String>) -> Result<(), String> {
        let (runs, offsets) = (&self.runs, &self.offsets);
        let mut sample = 0usize;
        for (k, &(first, per_chunk)) in runs.iter().enumerate() {
            if first == 0 {
                return Err("chunk numbers start at one".into());
            }
            let last = runs.get(k + 1).map(|n| n.0.saturating_sub(1)).unwrap_or(offsets.len() as u32);
            if per_chunk == 0 {
                // Runs may name the same chunks again, so walking an empty one
                // would cost runs times chunks; it only has to name chunks the
                // offset table holds (HOL-SEC-269).
                if first <= last && last as usize > offsets.len() {
                    return Err("chunk past the offset table".into());
                }
                continue;
            }
            for chunk in first..=last {
                let mut at = offsets.get(chunk as usize - 1).ok_or("chunk past the offset table")?;
                for _ in 0..per_chunk {
                    if sample >= self.count {
                        return Ok(());
                    }
                    let size = if self.fixed != 0 { self.fixed } else { *self.sizes.get(sample).ok_or("sample past the size table")? };
                    sample += 1;
                    let end = at.checked_add(u64::from(size)).filter(|e| *e <= len as u64).ok_or("sample past the file")?;
                    each(at as usize..end as usize)?;
                    at = end;
                }
            }
        }
        Ok(())
    }
}

fn is_heif(d: &[u8]) -> bool {
    d.len() >= 12
        && &d[4..8] == b"ftyp"
        && matches!(
            &d[8..12],
            b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1" | b"avif" | b"avis"
        )
}

/// Zeroes the Exif and XMP items of a HEIF or AVIF in place. The picture's own
/// rotation lives in item properties, so nothing about how it shows changes.
/// A movie beside the items, or a motion photo's clip, is stripped as a video.
fn strip_heif(d: &mut [u8]) -> Result<(), String> {
    let top = boxes(d, 0..d.len(), true)?;
    let mut budget = Budget::for_file(d.len());
    for b in top.iter() {
        match &b.kind {
            b"uuid" | b"gps " | b"sefd" => to_free(d, &b),
            b"udta" | b"meco" => free_meta(d, &b, &mut budget)?,
            _ => {}
        }
    }
    // An image sequence keeps a movie beside its items, with tracks and user
    // data of its own, which 0.14 never walked (HOL-SEC-307).
    if let Some(moov) = find(&top, b"moov") {
        let fragmented = find(&top, b"moof").is_some();
        let tracks = fragment_tracks(d, &top)?;
        strip_moov(d, &moov, fragmented, &mut budget)?;
        strip_fragments(d, &top, &tracks, &mut budget)?;
    }
    // A motion photo keeps its clip, a whole movie whose offsets count from
    // its own start, in a top-level `mpvd` box, which 0.14 sent with the
    // clip's location (HOL-SEC-308). A clip that does not parse refuses.
    for clip in top.iter().filter(|b| &b.kind == b"mpvd") {
        strip_movie(&mut d[clip.body..clip.end], &mut budget)?;
    }
    // An image sequence may keep its pictures in the movie alone; anything
    // else without its one item list is no HEIF this can clean.
    let metas = top.iter().filter(|b| &b.kind == b"meta").count();
    let names = match find(&top, b"meta") {
        Some(_) if metas > 1 => return Err("a second item list".into()),
        Some(meta) => {
            let kids = boxes(d, meta.body + 4..meta.end, false)?;
            strip_items(d, &kids, &mut budget, false)?;
            find(&kids, b"iinf").map_or(0..0, |b| b.start..b.end)
        }
        None if find(&top, b"moov").is_some() => 0..0,
        None => return Err("no meta box".into()),
    };
    // What no walk reaches (another item list, a picture item holding its
    // own Exif, an `xml ` box, a clip's deeper boxes) refuses the file; only
    // the item list's own entries name "Exif" (HOL-SEC-310).
    if metadata_left(&d[..names.start]) || metadata_left(&d[names.end..]) {
        return Err("metadata where the HEIF clean does not look".into());
    }
    Ok(())
}

/// Zeroes the Exif and XMP items an item list (a `meta` box's children)
/// names, wherever in `d` their extents lie. With `in_box` its table is read
/// only inside its `iloc`: a movie may hold many lists, and each reading on
/// to the file's end cost lists times the file. A HEIF's own list reads as
/// 0.14 read it.
fn strip_items(d: &mut [u8], kids: &Boxes, budget: &mut Budget, in_box: bool) -> Result<(), String> {
    let Some(iinf) = find(kids, b"iinf") else { return Ok(()) };
    // A second list or table is read by no one here: its items would leave.
    let count = |kind: &[u8; 4]| kids.iter().filter(|b| &b.kind == kind).count();
    if count(b"iinf") > 1 || count(b"iloc") > 1 {
        return Err("a second item table".into());
    }
    let targets = metadata_items(d, &iinf)?;
    if targets.is_empty() {
        return Ok(());
    }
    let iloc = find(kids, b"iloc").ok_or("metadata items without locations")?;
    let idat = find(kids, b"idat").map(|b| b.body);
    // The extents are counted against the budget first, then zeroed from a
    // copy of the table as it was read: the zeroing may reach the table itself
    // (HOL-SEC-269), and a range per extent held four times the file.
    let len = d.len();
    let src = &d[..if in_box { iloc.end } else { len }];
    let read_to = item_extents(src, iloc.body, len, idat, &targets, |r| budget.charge(&r))?;
    let table = d.get(iloc.body..read_to).ok_or("iloc read past the file")?.to_vec();
    item_extents(&table, 0, len, idat, &targets, |r| zero(d, r))?;
    Ok(())
}

/// Ids of the items holding Exif or XMP. A version 0 or 1 entry names only a
/// content type, so XMP there is told by it alone.
fn metadata_items(d: &[u8], iinf: &Bx) -> Result<Vec<u32>, String> {
    let version = *d.get(iinf.body).ok_or("empty iinf")?;
    let first = iinf.body + 4 + if version == 0 { 2 } else { 4 };
    let mut out = Vec::new();
    for infe in boxes(d, first..iinf.end, false)?.iter() {
        if &infe.kind != b"infe" {
            continue;
        }
        let v = *d.get(infe.body).ok_or("empty infe")?;
        let (id, item_type, rest) = if v < 2 {
            let rest = &d[(infe.body + 8).min(infe.end)..infe.end];
            (be16(d, infe.body + 4)? as u32, &b"mime"[..], rest)
        } else {
            let (id, after_id) = if v == 2 {
                (be16(d, infe.body + 4)? as u32, infe.body + 6)
            } else {
                (be32(d, infe.body + 4)?, infe.body + 8)
            };
            let item_type = d.get(after_id + 2..after_id + 6).ok_or("truncated infe")?;
            (id, item_type, &d[(after_id + 6).min(infe.end)..infe.end])
        };
        let is_xmp = item_type == b"mime"
            && rest.windows(7).any(|w| w.eq_ignore_ascii_case(b"rdf+xml"));
        if item_type == b"Exif" || is_xmp {
            out.push(id);
        }
    }
    Ok(out)
}

/// Walks an `iloc` whose body starts at `at` in `src` and hands `each` the
/// range, in a file of `len` bytes, of every extent of the given items.
/// Returns where in `src` the walk stopped reading.
fn item_extents(
    src: &[u8],
    at: usize,
    len: usize,
    idat: Option<usize>,
    ids: &[u32],
    mut each: impl FnMut(Range<usize>) -> Result<(), String>,
) -> Result<usize, String> {
    let version = *src.get(at).ok_or("empty iloc")?;
    let sizes = *src.get(at + 4).ok_or("truncated iloc")?;
    let more = *src.get(at + 5).ok_or("truncated iloc")?;
    let (offset_size, length_size) = ((sizes >> 4) as usize, (sizes & 0x0F) as usize);
    let base_size = (more >> 4) as usize;
    let index_size = if version >= 1 { (more & 0x0F) as usize } else { 0 };
    if [offset_size, length_size, base_size, index_size].iter().any(|s| ![0, 4, 8].contains(s)) {
        return Err("iloc field size".into());
    }
    let mut i = at + 6;
    let count = if version < 2 {
        i += 2;
        be16(src, i - 2)? as usize
    } else {
        i += 4;
        be32(src, i - 4)? as usize
    };
    let ids: std::collections::HashSet<u32> = ids.iter().copied().collect();
    let mut located = std::collections::HashSet::new();
    for _ in 0..count {
        let id = if version < 2 {
            i += 2;
            be16(src, i - 2)? as u32
        } else {
            i += 4;
            be32(src, i - 4)?
        };
        let method = if version >= 1 {
            i += 2;
            be16(src, i - 2)? & 0x0F
        } else {
            0
        };
        i += 2; // data_reference_index
        let base = be_sized(src, i, base_size)?;
        i += base_size;
        let extents = be16(src, i)? as usize;
        i += 2;
        let wanted = ids.contains(&id);
        if wanted {
            located.insert(id);
        }
        // An extent with no fields takes no bytes, so an item may list 65535 of
        // them for free; each reads as offset 0, length 0 (HOL-SEC-269).
        if index_size + offset_size + length_size == 0 {
            if wanted && extents > 0 {
                return Err("metadata item runs to the end of the file".into());
            }
            continue;
        }
        for _ in 0..extents {
            i += index_size;
            let off = be_sized(src, i, offset_size)?;
            i += offset_size;
            let size = be_sized(src, i, length_size)?;
            i += length_size;
            if !wanted {
                continue;
            }
            if size == 0 {
                return Err("metadata item runs to the end of the file".into());
            }
            let origin = match method {
                0 => 0u64,
                1 => idat.ok_or("idat item without idat")? as u64,
                _ => return Err("metadata item built from other items".into()),
            };
            let start = origin.checked_add(base).and_then(|s| s.checked_add(off)).ok_or("extent overflow")?;
            let end = start.checked_add(size).filter(|e| *e <= len as u64).ok_or("extent past the file")?;
            each(start as usize..end as usize)?;
        }
    }
    // An item no entry places keeps its bytes wherever they are.
    if located.len() < ids.len() {
        return Err("a metadata item without a location".into());
    }
    Ok(i)
}

// ── Matroska and WebM ───────────────────────────────────────────────────────

const EBML_HEADER: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const CLUSTER: u32 = 0x1F43_B675;
const INFO: u32 = 0x1549_A966;
const TAGS: u32 = 0x1254_C367;
const ATTACHMENTS: u32 = 0x1941_A469;
const CHAPTERS: u32 = 0x1043_A770;
const ATTACHED_FILE: u32 = 0x61A7;
const FILE_NAME: u32 = 0x466E;
const FILE_MEDIA_TYPE: u32 = 0x4660;
const CRC_32: u32 = 0xBF;
const DATE_UTC: u32 = 0x4461;
const TITLE: u32 = 0x7BA9;
/// Elements that sit directly in a Segment, so one of them ends an
/// unknown-size Cluster.
const SEGMENT_LEVEL: &[u32] =
    &[0x114D_9B74, INFO, 0x1654_AE6B, CLUSTER, 0x1C53_BB6B, ATTACHMENTS, CHAPTERS, TAGS];

fn element_id(d: &[u8], i: usize) -> Result<(u32, usize), String> {
    let b = *d.get(i).ok_or("truncated element")?;
    let len = b.leading_zeros() as usize + 1;
    if len > 4 {
        return Err("element id too long".into());
    }
    let raw = d.get(i..i + len).ok_or("truncated element id")?;
    Ok((raw.iter().fold(0u32, |v, x| (v << 8) | *x as u32), len))
}

/// An element size: its value, its width, and whether it is the "unknown" marker.
fn element_size(d: &[u8], i: usize) -> Result<(u64, usize, bool), String> {
    let b = *d.get(i).ok_or("truncated size")?;
    let len = b.leading_zeros() as usize + 1;
    if len > 8 {
        return Err("element size too long".into());
    }
    let raw = d.get(i..i + len).ok_or("truncated size")?;
    let first = if len == 8 { 0 } else { (raw[0] as u64) & ((1u64 << (8 - len)) - 1) };
    let v = raw[1..].iter().fold(first, |v, x| (v << 8) | *x as u64);
    Ok((v, len, v == (1u64 << (7 * len)) - 1))
}

/// Header of the element at `i`: id, payload start, and payload end (None for
/// an unknown size).
fn element(d: &[u8], i: usize, limit: usize) -> Result<(u32, usize, Option<usize>), String> {
    let (id, il) = element_id(d, i)?;
    let (size, sl, unknown) = element_size(d, i + il)?;
    let body = i + il + sl;
    if unknown {
        return Ok((id, body, None));
    }
    let end = (body as u64).checked_add(size).filter(|e| *e <= limit as u64).ok_or("element overruns its parent")?;
    Ok((id, body, Some(end as usize)))
}

/// Overwrites an element with a Void element of the same length.
fn void(d: &mut [u8], start: usize, end: usize) {
    let width = (end - start - 1).min(8);
    let payload = (end - start - 1 - width) as u64;
    d[start] = 0xEC;
    for k in 0..width {
        d[start + 1 + k] = (payload >> (8 * (width - 1 - k))) as u8;
    }
    d[start + 1] |= 1u8 << (8 - width);
    d[start + 1 + width..end].fill(0);
}

fn strip_matroska(d: &mut [u8]) -> Result<(), String> {
    let (id, _, end) = element(d, 0, d.len())?;
    if id != EBML_HEADER {
        return Err("no EBML header".into());
    }
    let mut i = end.ok_or("EBML header of unknown size")?;
    let mut saw_segment = false;
    while i < d.len() {
        let (id, body, end) = element(d, i, d.len())?;
        let end = end.unwrap_or(d.len());
        if id == SEGMENT {
            saw_segment = true;
            strip_segment(d, body, end)?;
        }
        i = end;
    }
    if saw_segment { Ok(()) } else { Err("no segment".into()) }
}

fn strip_segment(d: &mut [u8], from: usize, to: usize) -> Result<(), String> {
    let mut i = from;
    while i < to {
        let (id, body, end) = element(d, i, to)?;
        let end = match end {
            Some(e) => e,
            None if id == CLUSTER => cluster_end(d, body, to)?,
            None => return Err("element of unknown size".into()),
        };
        match id {
            TAGS => void(d, i, end),
            ATTACHMENTS => strip_attachments(d, body, end)?,
            INFO => {
                let mut k = body;
                while k < end {
                    let (child, _, child_end) = element(d, k, end)?;
                    let child_end = child_end.ok_or("info child of unknown size")?;
                    if child == DATE_UTC || child == TITLE {
                        void(d, k, child_end);
                    }
                    k = child_end;
                }
            }
            _ => {}
        }
        i = end;
    }
    Ok(())
}

/// Voids every attached file but a font: a picture keeps its own Exif
/// (HOL-SEC-306), and subtitles need their fonts, which hold no capture
/// details. Chapters stay too (Vitalik's call), titles and all. A CRC-32 of
/// the list goes once it no longer matches.
fn strip_attachments(d: &mut [u8], from: usize, to: usize) -> Result<(), String> {
    let mut voided = false;
    let mut k = from;
    while k < to {
        let (id, body, end) = element(d, k, to)?;
        let end = end.ok_or("attachment of unknown size")?;
        if id == ATTACHED_FILE && !is_font(d, body, end)? {
            void(d, k, end);
            voided = true;
        }
        k = end;
    }
    let mut k = from;
    while voided && k < to {
        let (id, _, end) = element(d, k, to)?;
        let end = end.ok_or("attachment of unknown size")?;
        if id == CRC_32 {
            void(d, k, end);
        }
        k = end;
    }
    Ok(())
}

/// Media types Matroska and players take for a font, besides `font/*`.
const FONT_TYPES: &[&[u8]] = &[
    b"application/x-truetype-font",
    b"application/x-font-ttf",
    b"application/x-font-otf",
    b"application/x-font-opentype",
    b"application/x-font",
    b"application/vnd.ms-opentype",
    b"application/font-sfnt",
    b"application/font-woff",
];
const FONT_NAMES: &[&[u8]] = &[b".ttf", b".otf", b".ttc", b".otc", b".woff", b".woff2"];

/// Whether an attached file is a font: by its media type, or by its name
/// when the type says nothing (none, or `application/octet-stream`). A file
/// typed as anything else is not one, whatever its name.
fn is_font(d: &[u8], from: usize, to: usize) -> Result<bool, String> {
    let (mut name, mut mime): (Option<&[u8]>, Option<&[u8]>) = (None, None);
    let mut k = from;
    while k < to {
        let (id, body, end) = element(d, k, to)?;
        let end = end.ok_or("attached file part of unknown size")?;
        // An EBML string may be padded with zero bytes.
        let value = d[body..end].split(|b| *b == 0).next().unwrap_or_default();
        match id {
            FILE_NAME if name.is_none() => name = Some(value),
            FILE_MEDIA_TYPE if mime.is_none() => mime = Some(value),
            _ => {}
        }
        k = end;
    }
    let mime = mime.unwrap_or_default();
    let mime = mime.split(|b| *b == b';').next().unwrap_or_default().trim_ascii();
    if mime.get(..5).is_some_and(|t| t.eq_ignore_ascii_case(b"font/")) || FONT_TYPES.iter().any(|t| mime.eq_ignore_ascii_case(t)) {
        return Ok(true);
    }
    let says_nothing = mime.is_empty() || mime.eq_ignore_ascii_case(b"application/octet-stream");
    let name = name.unwrap_or_default().trim_ascii();
    Ok(says_nothing && FONT_NAMES.iter().any(|x| name.len() >= x.len() && name[name.len() - x.len()..].eq_ignore_ascii_case(x)))
}

/// Where a Cluster written without a size ends: at the next Segment-level
/// element, or at the end of the Segment.
fn cluster_end(d: &[u8], from: usize, to: usize) -> Result<usize, String> {
    let mut i = from;
    while i < to {
        let (id, _) = element_id(d, i)?;
        if SEGMENT_LEVEL.contains(&id) {
            return Ok(i);
        }
        let (_, _, end) = element(d, i, to)?;
        i = end.ok_or("cluster child of unknown size")?;
    }
    Ok(to)
}

// ── AVI ─────────────────────────────────────────────────────────────────────

fn strip_avi(d: &mut [u8]) -> Result<(), String> {
    let end = 8usize.checked_add(le32(d, 4)? as usize).filter(|e| *e <= d.len()).ok_or("truncated RIFF")?;
    strip_riff_chunks(d, 12, end, 0)
}

/// How deep header lists may nest. A real AVI nests them once, and each level
/// is a call, so a crafted file must not choose the depth (HOL-SEC-268).
const MAX_LIST_DEPTH: usize = 16;

/// Turns the INFO list and the capture date into JUNK chunks of the same size.
fn strip_riff_chunks(d: &mut [u8], from: usize, to: usize, depth: usize) -> Result<(), String> {
    let mut i = from;
    while i + 8 <= to {
        let len = le32(d, i + 4)? as usize;
        let end = (i + 8).checked_add(len).filter(|e| *e <= to).ok_or("chunk overruns its list")?;
        let is_info = &d[i..i + 4] == b"LIST" && d.get(i + 8..i + 12) == Some(b"INFO".as_slice());
        if is_info || &d[i..i + 4] == b"IDIT" {
            d[i..i + 4].copy_from_slice(b"JUNK");
            d[i + 8..end].fill(0);
        } else if &d[i..i + 4] == b"LIST" && d.get(i + 8..i + 12) == Some(b"hdrl".as_slice()) {
            if depth >= MAX_LIST_DEPTH {
                return Err("header lists nest too deep".into());
            }
            strip_riff_chunks(d, i + 12, end, depth + 1)?;
        }
        i = (end + (len & 1)).min(to);
    }
    Ok(())
}

// ── still images ────────────────────────────────────────────────────────────

/// The Exif orientation (1 to 8) in a TIFF block, if it has one.
fn exif_orientation(tiff: &[u8]) -> Option<u16> {
    let le = match tiff.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let t = Tiff { d: tiff, le };
    let rd16 = |o: usize| t.u16(o).ok();
    let rd32 = |o: usize| t.u32(o).ok();
    if rd16(2)? != 42 {
        return None;
    }
    let ifd = rd32(4)? as usize;
    let n = rd16(ifd)? as usize;
    // An entry past the block cannot match, and a crafted count walked 65535
    // of them for every EXIF chunk of a WebP (HOL-SEC-301).
    (0..n)
        .map(|k| ifd + 2 + 12 * k)
        .take_while(|&e| e + 2 <= tiff.len())
        .find(|&e| rd16(e) == Some(0x0112))
        .and_then(|e| rd16(e + 8))
        .filter(|v| (1..=8).contains(v))
}

/// A TIFF block holding nothing but an orientation.
fn orientation_tiff(o: u16) -> Vec<u8> {
    let mut t = b"MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
    t.extend_from_slice(&o.to_be_bytes());
    t.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    t
}

/// The Exif payload of an APP1 segment or a WebP EXIF chunk, past any
/// "Exif\0\0" prefix.
fn exif_tiff(payload: &[u8]) -> &[u8] {
    payload.strip_prefix(b"Exif\0\0").unwrap_or(payload)
}

/// Which JPEG marker segments survive: an allowlist of what a decoder reads.
/// A segment neither kept nor [dropped](drops_jpeg_segment) refuses the file
/// (HOL-SEC-289).
fn keeps_jpeg_segment(marker: u8, payload: &[u8]) -> bool {
    match marker {
        // Frame headers (baseline to lossless, Huffman and arithmetic), DHT,
        // DAC, scan, DQT, DNL, DRI.
        0xC0..=0xC7 | 0xC9..=0xCF | 0xDA..=0xDD => true,
        // JFIF and the field layout of a Motion JPEG frame. JFXX goes: no
        // decoder reads it, and its thumbnail is a JPEG no walk cleans.
        0xE0 => payload.starts_with(b"JFIF\0") || payload.starts_with(b"AVI1"),
        0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
        // Adobe's colour transform, which CMYK pictures need to decode.
        0xEE => payload.starts_with(b"Adobe"),
        _ => false,
    }
}

/// JPEG marker segments that leave the file: application blocks (Exif, XMP,
/// IPTC, maker data, MPF) and comments. Reserved kinds, hierarchical and
/// extension markers are neither kept nor dropped: libjpeg refuses them too,
/// and a damaged Exif or comment marker lands there.
fn drops_jpeg_segment(marker: u8) -> bool {
    matches!(marker, 0xE0..=0xEF | 0xFE)
}

/// What a sent JPEG keeps of a segment: the first `n` bytes of its payload,
/// or nothing. Any other kind, a kept one unlike its own fields, or a kept
/// application block holding metadata refuses the file.
fn jpeg_segment_judged(marker: u8, payload: &[u8]) -> Result<Option<usize>, String> {
    if !keeps_jpeg_segment(marker, payload) {
        return if drops_jpeg_segment(marker) { Ok(None) } else { Err(format!("a JPEG marker 0x{marker:02X} no sent picture holds")) };
    }
    if !jpeg_segment_fits(marker, payload) {
        return Err(format!("a JPEG 0x{marker:02X} block of the wrong length"));
    }
    let kept = &payload[..jpeg_fields_len(marker, payload)];
    if (0xE0..=0xEF).contains(&marker) && metadata_left(kept) {
        return Err("a kept JPEG block holds metadata".into());
    }
    Ok(Some(kept.len()))
}

/// How much of a kept application block its own fields define: JFIF and its
/// thumbnail (with Apple's `AMPF` after it), a Motion JPEG field layout,
/// Adobe's colour transform. The rest, encoder padding or what a damaged
/// length swallowed, is cut.
fn jpeg_fields_len(marker: u8, p: &[u8]) -> usize {
    let n = match marker {
        0xE0 if p.starts_with(b"JFIF\0") => match p.get(12..14) {
            Some(&[x, y]) => {
                let n = 14 + 3 * x as usize * y as usize;
                n + if p.get(n..).is_some_and(|r| r.starts_with(b"AMPF")) { 4 } else { 0 }
            }
            _ => p.len(),
        },
        0xE0 => 14,
        0xEE => 12,
        _ => p.len(),
    };
    n.min(p.len())
}

/// The ICC profile a JPEG's APP2 chunks carry: what its header declares and
/// what the chunks hold. A set that does not add up refuses the file, since
/// a damaged chunk length swallows the blocks after it.
#[derive(Default)]
struct IccChunks {
    declared: Option<usize>,
    held: usize,
}

impl IccChunks {
    fn add(&mut self, marker: u8, payload: &[u8]) {
        if marker != 0xE2 {
            return;
        }
        let data = payload.get(14..).unwrap_or_default();
        if payload.get(12) == Some(&1) {
            self.declared = Some(data.get(..4).map_or(usize::MAX, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize));
        }
        self.held += data.len();
    }

    fn check(&self) -> Result<(), String> {
        if self.held > 0 && self.declared != Some(self.held) {
            return Err("ICC profile chunks that do not add up".into());
        }
        Ok(())
    }
}

/// Whether a kept segment holds what its own fields say and nothing more,
/// as libjpeg demands: a block whose marker was damaged into a kept kind
/// fails here.
fn jpeg_segment_fits(marker: u8, p: &[u8]) -> bool {
    let tables = |size: &dyn Fn(&[u8]) -> Option<usize>| {
        let mut i = 0;
        while i < p.len() {
            match size(&p[i..]) {
                Some(n) => i += n,
                None => return false,
            }
        }
        i == p.len()
    };
    match marker {
        // Precision, height, width, then three bytes per component.
        0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => p.get(5).is_some_and(|&n| n > 0 && p.len() == 6 + 3 * n as usize),
        0xDA => p.first().is_some_and(|&n| n <= 4 && p.len() == 4 + 2 * n as usize),
        0xDC | 0xDD => p.len() == 2,
        // Table and value pairs: a DC pair's lower bound under its upper, an
        // AC pair's value 1 to 63.
        0xCC => p.len().is_multiple_of(2) && p.chunks(2).all(|c| c[0] < 0x20 && if c[0] < 0x10 { (c[1] & 0x0F) <= (c[1] >> 4) } else { (1..=63).contains(&c[1]) }),
        // Tables of 8 or 16 bit values, numbered 0 to 3.
        0xDB => tables(&|t| match t[0] {
            0x00..=0x03 => Some(65),
            0x10..=0x13 => Some(129),
            _ => None,
        }),
        // Class 0 or 1, tables 0 to 3, then sixteen code counts and the codes.
        0xC4 => tables(&|t| {
            let counts = t.get(1..17).filter(|_| matches!(t[0], 0x00..=0x03 | 0x10..=0x13))?;
            let codes = counts.iter().map(|&n| n as usize).sum::<usize>();
            (codes <= 256).then_some(17 + codes)
        }),
        _ => true,
    }
}

/// The orientation a JPEG's Exif asks for, when it is not upright.
fn jpeg_orientation(d: &[u8]) -> Option<u16> {
    let mut i = 2;
    while i + 4 <= d.len() && d[i] == 0xFF {
        let marker = d[i + 1];
        match marker {
            0xFF => i += 1,
            0xDA | 0xD9 => return None,
            0x01 | 0xD0..=0xD7 => i += 2,
            _ => {
                let end = i + 2 + be16(d, i + 2).ok()? as usize;
                let payload = d.get(i + 4..end)?;
                if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
                    return exif_orientation(exif_tiff(payload)).filter(|o| *o != 1);
                }
                i = end;
            }
        }
    }
    None
}

/// A JPEG, or a Motion JPEG stream: pictures laid end to end, each cleaned,
/// none dropped; a later picture that does not parse (a recording cut short)
/// ends the stream where its walk stopped when the file's end cut a segment
/// of a kind a sent JPEG keeps, and goes on at the next picture when one
/// starts there (HOL-SEC-289); any other failed walk refuses the stream. Nothing the walk did not read leaves
/// (HOL-SEC-283, HOL-SEC-287). A multi-picture file (MPF: a second view, a
/// gain map) leaves as its first picture; any other trailer, or a block
/// holding no picture, goes. Each carries metadata of its own.
fn strip_jpeg(d: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(d.len());
    let (mut at, mut multi_picture, _) = strip_jpeg_picture(d, &mut out, &mut 0, false)?;
    while !multi_picture && d[at..].starts_with(&[0xFF, 0xD8, 0xFF]) {
        let kept = out.len();
        let mut walked = 0;
        match strip_jpeg_picture(&d[at..], &mut out, &mut walked, true) {
            Ok((end, mpf, true)) => {
                at += end;
                multi_picture = mpf;
            }
            Ok(_) => {
                out.truncate(kept);
                break;
            }
            Err(e) => {
                let tail = &d[at + walked..];
                if !cut_segment_kept(tail) {
                    return Err(e);
                }
                // A frame without its end: the next starts where its walk stopped.
                if tail.starts_with(&[0xFF, 0xD8, 0xFF]) {
                    at += walked;
                    continue;
                }
                break;
            }
        }
    }
    Ok(out)
}

/// Whether `tail`, where a later picture's walk failed, is a cut that ends a
/// stream cleanly: one segment the file's end cut, of a kind a sent JPEG
/// keeps, or the next picture. Damage (a length under 2, no marker, a block
/// a sent JPEG drops) refuses.
fn cut_segment_kept(tail: &[u8]) -> bool {
    match tail {
        [] | [0xFF] | [0xFF, 0xD8, ..] => true,
        [0xFF, marker, rest @ ..] => {
            let cut = match rest {
                [a, b, ..] => 2 + u16::from_be_bytes([*a, *b]) as usize > tail.len(),
                _ => true,
            };
            cut && keeps_jpeg_segment(*marker, tail.get(4..).unwrap_or_default())
        }
        _ => false,
    }
}

/// Cleans the picture `d` starts with into `out`: where it ends, whether it
/// names further pictures (MPF), and whether it holds image data. `walked`
/// is where its walk stopped: everything before it is in `out`, cleaned. In
/// a `later` picture of a stream a picture start is no segment.
fn strip_jpeg_picture(d: &[u8], out: &mut Vec<u8>, walked: &mut usize, later: bool) -> Result<(usize, bool, bool), String> {
    let orientation = jpeg_orientation(d);
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut placed = false;
    let mut saw_scan = false;
    let mut multi_picture = false;
    let mut icc = IccChunks::default();
    let mut scan_data = 0;
    let mut i = 2;
    while i < d.len() {
        *walked = i;
        if d[i] != 0xFF {
            return Err("expected a JPEG marker".into());
        }
        let marker = *d.get(i + 1).ok_or("truncated marker")?;
        match marker {
            0xFF => {
                i += 1;
                continue;
            }
            0xD9 => {
                icc.check()?;
                out.extend_from_slice(&[0xFF, 0xD9]);
                return Ok((i + 2, multi_picture, saw_scan));
            }
            0x01 | 0xD0..=0xD7 => {
                out.extend_from_slice(&d[i..i + 2]);
                i += 2;
                continue;
            }
            0xD8 if later => return Err("a picture starts inside a picture".into()),
            _ => {}
        }
        let len = be16(d, i + 2)? as usize;
        let end = i + 2 + len;
        if len < 2 || end > d.len() {
            return Err("JPEG segment overruns the file".into());
        }
        if !placed && marker != 0xE0 {
            placed = true;
            if let Some(o) = orientation {
                let tiff = orientation_tiff(o);
                out.extend_from_slice(&[0xFF, 0xE1]);
                out.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
                out.extend_from_slice(b"Exif\0\0");
                out.extend_from_slice(&tiff);
            }
        }
        multi_picture |= marker == 0xE2 && d[i + 4..end].starts_with(b"MPF\0");
        if let Some(n) = jpeg_segment_judged(marker, &d[i + 4..end])? {
            icc.add(marker, &d[i + 4..end]);
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&((n + 2) as u16).to_be_bytes());
            out.extend_from_slice(&d[i + 4..i + 4 + n]);
        }
        i = end;
        if marker == 0xDA {
            saw_scan = true;
            scan_data = i;
            let j = entropy_end(d, i);
            out.extend_from_slice(&d[i..j]);
            i = j;
        }
    }
    *walked = i;
    // A picture without its end: what ran on as scan data may be a trailer
    // whose start was damaged (a motion photo's clip, Samsung's capture data).
    if saw_scan && (metadata_left(&d[scan_data..]) || [b"SEFH", b"SEFT", b"ftyp"].iter().any(|m| d[scan_data..].windows(4).any(|w| w == *m))) {
        *walked = scan_data;
        return Err("a picture without its end holds a trailer".into());
    }
    icc.check()?;
    if saw_scan { Ok((d.len(), multi_picture, true)) } else { Err("no image data".into()) }
}

/// End of the entropy-coded data that follows a scan header: the next marker
/// that is not a stuffed byte or a restart.
fn entropy_end(d: &[u8], mut j: usize) -> usize {
    while j + 1 < d.len() {
        if d[j] == 0xFF {
            match d[j + 1] {
                0x00 | 0xD0..=0xD7 => j += 2,
                0xFF => j += 1,
                _ => return j,
            }
        } else {
            j += 1;
        }
    }
    d.len()
}

/// PNG chunks that change how the picture looks or animates. Everything else
/// ancillary (text, Exif, timestamps, provenance) is dropped.
const PNG_KEEP: &[&[u8; 4]] = &[
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"bKGD", b"pHYs", b"cICP", b"mDCV", b"mDCv", b"cLLI", b"cLLi", b"acTL", b"fcTL", b"fdAT",
];

fn strip_png(d: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = d[..8].to_vec();
    let mut i = 8;
    loop {
        let len = be32(d, i)? as usize;
        let end = (i + 12).checked_add(len).filter(|e| *e <= d.len()).ok_or("PNG chunk overruns the file")?;
        let kind = &d[i + 4..i + 8];
        let critical = kind[0].is_ascii_uppercase();
        if critical || PNG_KEEP.iter().any(|k| k.as_slice() == kind) {
            out.extend_from_slice(&d[i..end]);
        }
        i = end;
        if kind == b"IEND" {
            return Ok(out);
        }
    }
}

fn strip_webp(d: &[u8]) -> Result<Vec<u8>, String> {
    let riff_end = 8usize.checked_add(le32(d, 4)? as usize).filter(|e| *e <= d.len()).ok_or("truncated RIFF")?;
    let mut out = d[..12].to_vec();
    let mut vp8x = None;
    let mut orientation = None;
    let mut i = 12;
    while i < riff_end {
        let len = le32(d, i + 4)? as usize;
        let end = (i + 8).checked_add(len).filter(|e| *e <= riff_end).ok_or("WebP chunk overruns the file")?;
        let padded = (end + (len & 1)).min(riff_end);
        match &d[i..i + 4] {
            b"EXIF" => {
                orientation = orientation.or(exif_orientation(exif_tiff(&d[i + 8..end])).filter(|o| *o != 1));
            }
            b"XMP " => {}
            kind => {
                if kind == b"VP8X" {
                    vp8x = Some(out.len());
                }
                out.extend_from_slice(&d[i..padded]);
            }
        }
        i = padded;
    }
    if let Some(at) = vp8x {
        let flags = out.get_mut(at + 8).ok_or("truncated VP8X")?;
        // XMP and EXIF present flags.
        *flags &= !0x0C;
        if let Some(o) = orientation {
            *flags |= 0x08;
            let tiff = orientation_tiff(o);
            out.extend_from_slice(b"EXIF");
            out.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
            out.extend_from_slice(&tiff);
        }
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

// ── TIFF and DNG ────────────────────────────────────────────────────────────

/// Tags a TIFF or DNG keeps: what lays out, decodes and colours its pictures.
/// Every other tag goes (Exif, GPS, XMP, IPTC, Photoshop and maker data,
/// GeoTIFF, names, times, serial numbers), as a JPEG's Exif does. Sorted.
const TIFF_KEEP: &[u16] = &[
    // Baseline and extension TIFF.
    0x00FE, 0x00FF, 0x0100, 0x0101, 0x0102, 0x0103, 0x0106, 0x0107, 0x0108, 0x0109, 0x010A,
    0x0111, 0x0112, 0x0115, 0x0116, 0x0117, 0x0118, 0x0119, 0x011A, 0x011B, 0x011C, 0x0122,
    0x0123, 0x0124, 0x0125, 0x0128, 0x0129, 0x012D, 0x013D, 0x013E, 0x013F, 0x0140, 0x0141,
    0x0142, 0x0143, 0x0144, 0x0145, 0x014A, 0x014C, 0x014D, 0x014E, 0x0150, 0x0152, 0x0153,
    0x0154, 0x0155, 0x0156, 0x015A, 0x015B, 0x0200, 0x0201, 0x0202, 0x0203, 0x0205, 0x0206,
    0x0211, 0x0212, 0x0213, 0x0214,
    // TIFF/EP's colour filter array, the ICC profile.
    0x828D, 0x828E, 0x8773,
    // DNG, without the camera's serial number, lens, private data, original
    // file, unique ids, preview software and times, or extra profile IFDs.
    0xC612, 0xC613, 0xC614, 0xC616, 0xC617, 0xC618, 0xC619, 0xC61A, 0xC61B, 0xC61C, 0xC61D,
    0xC61E, 0xC61F, 0xC620, 0xC621, 0xC622, 0xC623, 0xC624, 0xC625, 0xC626, 0xC627, 0xC628,
    0xC629, 0xC62A, 0xC62B, 0xC62C, 0xC62D, 0xC62E, 0xC631, 0xC632, 0xC633, 0xC65A, 0xC65B,
    0xC65C, 0xC68D, 0xC68E, 0xC68F, 0xC690, 0xC691, 0xC692, 0xC6BF, 0xC6F3, 0xC6F4, 0xC6F6,
    0xC6F7, 0xC6F8, 0xC6F9, 0xC6FA, 0xC6FB, 0xC6FC, 0xC6FD, 0xC6FE, 0xC714, 0xC715, 0xC71A,
    0xC71C, 0xC71E, 0xC71F, 0xC725, 0xC726, 0xC740, 0xC741, 0xC74E, 0xC761, 0xC791, 0xC792,
    0xC793, 0xC7A3, 0xC7A4, 0xC7A5, 0xC7A6, 0xC7A7, 0xC7A8, 0xC7B5, 0xC7E9, 0xC7EA, 0xC7EB,
    0xC7EC, 0xC7ED, 0xC7EE, 0xCD2D, 0xCD2E, 0xCD30, 0xCD31, 0xCD32, 0xCD33, 0xCD34, 0xCD35,
    0xCD36, 0xCD37, 0xCD38, 0xCD39, 0xCD3A, 0xCD3F, 0xCD40, 0xCD43, 0xCD46, 0xCD47, 0xCD48,
    0xCD49, 0xCD4A, 0xCD4B,
];

/// Old-style JPEG tables point into the file with no length, so a picture
/// that needs them cannot be kept whole.
const TIFF_REFUSE: &[u16] = &[0x0207, 0x0208, 0x0209];
const SUB_IFDS: u16 = 0x014A;
/// IFDs only a removed tag reaches: Exif, GPS, interoperability.
const TIFF_REMOVED_IFDS: &[u16] = &[0x8769, 0x8825, 0xA005];
/// Picture data as (offsets, lengths) tags: strips, tiles, a JPEG thumbnail.
const TIFF_DATA: [(u16, u16); 3] = [(0x0111, 0x0117), (0x0144, 0x0145), (0x0201, 0x0202)];
/// Pages, sub-images and metadata IFDs one file may hold.
const MAX_IFDS: usize = 4096;
/// Compressions whose strips and tiles are JPEG streams: old-style JPEG,
/// JPEG, and DNG's lossy JPEG.
const TIFF_JPEG: &[u64] = &[6, 7, 34892];
const COMPRESSION: u16 = 0x0103;
const JPEG_TABLES: u16 = 0x015B;

fn tiff_keeps(tag: u16) -> bool {
    TIFF_KEEP.binary_search(&tag).is_ok()
}

#[derive(Clone, Copy)]
struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
}

struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    at: usize,
}

/// Where an entry's value sits.
enum Value {
    /// In the entry itself.
    Inline,
    At(Range<usize>),
    /// A type TIFF does not define, so its size is unknown.
    Unknown,
}

impl Tiff<'_> {
    fn u16(self, i: usize) -> Result<u16, String> {
        let b = self.d.get(i..i.checked_add(2).ok_or("truncated")?).ok_or("truncated")?;
        Ok(if self.le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    }

    fn u32(self, i: usize) -> Result<u32, String> {
        let b = self.d.get(i..i.checked_add(4).ok_or("truncated")?).ok_or("truncated")?;
        let a = [b[0], b[1], b[2], b[3]];
        Ok(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }

    fn entries(self, ifd: usize) -> Result<usize, String> {
        Ok(self.u16(ifd)? as usize)
    }

    fn entry(self, ifd: usize, k: usize) -> Result<Entry, String> {
        let at = ifd + 2 + 12 * k;
        Ok(Entry { tag: self.u16(at)?, kind: self.u16(at + 2)?, count: self.u32(at + 4)?, at })
    }

    fn value(self, e: &Entry) -> Result<Value, String> {
        let size: u64 = match e.kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 | 16..=18 => 8,
            _ => return Ok(Value::Unknown),
        };
        let len = size * e.count as u64;
        if len <= 4 {
            return Ok(Value::Inline);
        }
        let from = self.u32(e.at + 8)? as u64;
        if from + len > self.d.len() as u64 {
            return Err("a value past the end".into());
        }
        Ok(Value::At(from as usize..(from + len) as usize))
    }

    /// Number `k` of an entry holding offsets or lengths.
    fn number(self, e: &Entry, k: usize) -> Result<u64, String> {
        let base = match self.value(e)? {
            Value::Inline => e.at + 8,
            Value::At(r) => r.start,
            Value::Unknown => return Err("offsets of an unknown type".into()),
        };
        match e.kind {
            3 => self.u16(base + 2 * k).map(u64::from),
            4 | 13 => self.u32(base + 4 * k).map(u64::from),
            _ => Err("offsets of an unexpected type".into()),
        }
    }
}

/// One bit for each byte of a file.
struct ByteSet(Vec<u64>);

impl ByteSet {
    fn new(len: usize) -> Self {
        ByteSet(vec![0; len.div_ceil(64)])
    }

    fn has(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 == 1
    }

    fn add(&mut self, r: Range<usize>) {
        for i in r {
            self.0[i / 64] |= 1 << (i % 64);
        }
    }

    fn touches(&self, r: Range<usize>) -> bool {
        r.into_iter().any(|i| self.has(i))
    }
}

/// Every IFD a TIFF reaches, start to (end, kept), walked without recursion.
fn tiff_ifds(t: Tiff) -> Result<std::collections::BTreeMap<usize, (usize, bool)>, String> {
    walk_ifds(t, true, |kept, tag| {
        if TIFF_REMOVED_IFDS.contains(&tag) {
            Some(false)
        } else if kept && tag == SUB_IFDS {
            Some(true)
        } else {
            None
        }
    })
}

/// Every IFD a TIFF reaches from its first, start to (end, kind), walked
/// without recursion: `child` names the kind of IFD a pointer tag in an IFD
/// of a kind reaches, if it follows it; a next IFD keeps its kind. IFDs may
/// not overlap, which also ends a chain that loops. Pointer arrays may, and
/// zero pointers reach no IFD, so the arrays read share one budget.
fn walk_ifds<K: Copy>(
    t: Tiff,
    first: K,
    child: impl Fn(K, u16) -> Option<K>,
) -> Result<std::collections::BTreeMap<usize, (usize, K)>, String> {
    let mut ifds = std::collections::BTreeMap::new();
    let mut budget = Budget::for_file(t.d.len());
    let mut todo = vec![(t.u32(4)? as usize, first)];
    let push = |todo: &mut Vec<(usize, K)>, found: usize, at: u64, kind: K| {
        if found + todo.len() >= MAX_IFDS {
            return Err::<(), String>("too many IFDs".into());
        }
        todo.push((at as usize, kind));
        Ok(())
    };
    while let Some((ifd, kind)) = todo.pop() {
        let n = t.entries(ifd)?;
        let end = ifd.checked_add(2 + 12 * n + 4).filter(|e| *e <= t.d.len()).ok_or("an IFD past the end")?;
        if ifds.range(..end).next_back().is_some_and(|(_, &(to, _))| to > ifd) {
            return Err("IFDs overlap".into());
        }
        ifds.insert(ifd, (end, kind));
        for k in 0..n {
            let e = t.entry(ifd, k)?;
            let Some(reached) = child(kind, e.tag) else { continue };
            if let Value::At(r) = t.value(&e)? {
                budget.charge(&r)?;
            }
            for j in 0..e.count as usize {
                let at = t.number(&e, j)?;
                if at != 0 {
                    push(&mut todo, ifds.len(), at, reached)?;
                }
            }
        }
        let next = t.u32(end - 4)?;
        if next != 0 {
            push(&mut todo, ifds.len(), next as u64, kind)?;
        }
    }
    Ok(ifds)
}

/// Walks a JPEG that a TIFF keeps, from its start to its first scan (or the
/// end of a tables-only stream), and adds the payload of every segment a sent
/// JPEG drops to `blank`. Markers and lengths stay, so nothing moves. Returns
/// the bytes walked; a stream that cannot be walked is refused.
fn embedded_jpeg(d: &[u8], r: Range<usize>, blank: &mut ByteSet) -> Result<Range<usize>, String> {
    if r.is_empty() {
        // A sparse strip or tile holds no bytes.
        return Ok(r);
    }
    let s = d.get(r.clone()).ok_or("a JPEG past the end")?;
    if !s.starts_with(&[0xFF, 0xD8]) {
        return Err("a JPEG picture that does not start as one".into());
    }
    let mut icc = IccChunks::default();
    let mut i = 2;
    loop {
        if *s.get(i).ok_or("a JPEG picture cut before its scan")? != 0xFF {
            return Err("expected a JPEG marker".into());
        }
        let marker = *s.get(i + 1).ok_or("truncated marker")?;
        match marker {
            0xFF => {
                i += 1;
                continue;
            }
            0xD9 => return icc.check().map(|_| r.start..r.start + i + 2),
            0x01 | 0xD0..=0xD7 => {
                i += 2;
                continue;
            }
            0x00 | 0xD8 => return Err("not a JPEG marker".into()),
            _ => {}
        }
        let len = be16(s, i + 2)? as usize;
        let end = i + 2 + len;
        if len < 2 || end > s.len() {
            return Err("JPEG segment overruns its picture".into());
        }
        if marker == 0xDA {
            return icc.check().map(|_| r.start..r.start + end);
        }
        // Nothing moves here: what a sent JPEG would not copy becomes zeros.
        let kept = jpeg_segment_judged(marker, &s[i + 4..end])?;
        if kept.is_some() {
            icc.add(marker, &s[i + 4..end]);
        }
        blank.add(r.start + i + 4 + kept.unwrap_or(0)..r.start + end);
        i = end;
    }
}

/// Removes a TIFF's metadata in place: each kept IFD keeps only its
/// [`TIFF_KEEP`] entries, moved up its own table, and every byte that no kept
/// entry, table or picture names becomes zero; a JPEG it keeps (a thumbnail,
/// JPEG strips or tiles, JPEG tables) loses its own Exif, XMP and comments.
/// Nothing moves, so every offset stays valid and nothing is re-encoded. A
/// file this cannot clean with certainty is refused.
fn strip_tiff(d: &mut [u8]) -> Result<(), String> {
    let le = d.starts_with(b"II");
    let t = Tiff { d: &*d, le };
    match t.u16(2)? {
        42 => {}
        43 => return Err("a BigTIFF".into()),
        _ => return Err("not a TIFF".into()),
    }
    let ifds = tiff_ifds(t)?;
    let mut tables = ByteSet::new(d.len());
    for (&from, &(to, _)) in &ifds {
        tables.add(from..to);
    }
    let mut keep = ByteSet::new(d.len());
    let mut budget = Budget::for_file(d.len());
    // A set, not a list: a crafted JPEG of 4-byte segments would make a list
    // several times the file.
    let mut blank = ByteSet::new(d.len());
    // What a kept picture reads may not lie in any IFD, which is about to change.
    let place = |keep: &mut ByteSet, budget: &mut Budget, r: Range<usize>| -> Result<(), String> {
        budget.charge(&r)?;
        if tables.touches(r.clone()) {
            return Err("picture data inside an IFD".into());
        }
        keep.add(r);
        Ok(())
    };
    place(&mut keep, &mut budget, 0..8)?;
    for (&ifd, _) in ifds.iter().filter(|(_, (_, kept))| *kept) {
        let n = t.entries(ifd)?;
        let mut held = 0;
        let mut data: [Option<Entry>; 6] = Default::default();
        let mut compression = 1;
        for k in 0..n {
            let e = t.entry(ifd, k)?;
            if TIFF_REFUSE.contains(&e.tag) {
                return Err("old-style JPEG tables".into());
            }
            if !tiff_keeps(e.tag) {
                continue;
            }
            held += 1;
            if e.tag == COMPRESSION {
                compression = t.number(&e, 0)?;
            }
            match t.value(&e)? {
                Value::Inline => {}
                Value::At(r) => {
                    place(&mut keep, &mut budget, r.clone())?;
                    if e.tag == JPEG_TABLES {
                        budget.charge(&embedded_jpeg(t.d, r, &mut blank)?)?;
                    }
                }
                Value::Unknown => return Err("a kept tag of an unknown type".into()),
            }
            if let Some(slot) = TIFF_DATA.iter().flat_map(|(o, l)| [*o, *l]).position(|tag| tag == e.tag) {
                data[slot] = Some(e);
            }
        }
        keep.add(ifd..ifd + 2 + 12 * held + 4);
        for (p, pair) in data.as_chunks::<2>().0.iter().enumerate() {
            let (Some(offsets), lengths) = (&pair[0], &pair[1]) else { continue };
            // The third pair is a JPEG thumbnail or preview whatever the compression.
            let jpeg = p == 2 || TIFF_JPEG.contains(&compression);
            let lengths = lengths.as_ref().ok_or("picture data without its lengths")?;
            if offsets.count != lengths.count {
                return Err("picture offsets and lengths differ in number".into());
            }
            for k in 0..offsets.count as usize {
                let (at, len) = (t.number(offsets, k)?, t.number(lengths, k)?);
                if at + len > d.len() as u64 {
                    return Err("picture data past the end".into());
                }
                let r = at as usize..(at + len) as usize;
                place(&mut keep, &mut budget, r.clone())?;
                if jpeg {
                    budget.charge(&embedded_jpeg(t.d, r, &mut blank)?)?;
                }
            }
        }
    }
    // What a removed tag names may not be anything kept, or it would stay.
    for (&ifd, &(_, kept)) in &ifds {
        for k in 0..t.entries(ifd)? {
            let e = t.entry(ifd, k)?;
            if kept && tiff_keeps(e.tag) {
                continue;
            }
            if let Value::At(r) = t.value(&e)? {
                budget.charge(&r)?;
                if keep.touches(r) {
                    return Err("removed metadata shares bytes with the picture".into());
                }
            }
        }
    }
    for (&ifd, _) in ifds.iter().filter(|(_, (_, kept))| *kept) {
        let n = Tiff { d: &*d, le }.entries(ifd)?;
        let next = Tiff { d: &*d, le }.u32(ifd + 2 + 12 * n)?;
        let mut w = ifd + 2;
        for k in 0..n {
            let at = ifd + 2 + 12 * k;
            if tiff_keeps(Tiff { d: &*d, le }.u16(at)?) {
                d.copy_within(at..at + 12, w);
                w += 12;
            }
        }
        let held = ((w - ifd - 2) / 12) as u16;
        let held = if le { held.to_le_bytes() } else { held.to_be_bytes() };
        d[ifd..ifd + 2].copy_from_slice(&held);
        let next = if le { next.to_le_bytes() } else { next.to_be_bytes() };
        d[w..w + 4].copy_from_slice(&next);
    }
    for (i, b) in d.iter_mut().enumerate() {
        if !keep.has(i) || blank.has(i) {
            *b = 0;
        }
    }
    Ok(())
}

// ── camera raw ──────────────────────────────────────────────────────────────

/// Camera raw files other than DNG. Those whose layout a location-only clean
/// can vouch for are cleaned; every other one is refused (HOL-SEC-278).
pub(crate) const RAW_EXTS: &[&str] = &[
    "3fr", "ari", "arq", "arw", "bay", "braw", "cap", "cr2", "cr3", "crm", "crw", "cs1", "dc2", "dcr", "dcs", "drf", "eip",
    "erf", "fff", "iiq", "k25", "kc2", "kdc", "mdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "ori", "pef", "ptx",
    "pxn", "qtk", "r3d", "raf", "raw", "rdc", "rw2", "rwl", "rwz", "sr2", "srf", "srw", "sti", "x3f",
];

/// How camera files start: TIFF, Panasonic, Olympus, Fujifilm, Sigma,
/// Minolta, Phase One and old Canon raws, and a JPEG.
const RAW_MAGICS: &[&[u8]] = &[
    b"II*\0", b"MM\0*", b"IIU\0", b"IIRO", b"IIRS", b"MMOR", b"FUJIFILM", b"FOVb", b"\0MRM", b"IIII", b"MMMM",
    b"II\x1a\0\0\0HEAPCCDR", b"\xFF\xD8\xFF",
];

/// Whose maker note a TIFF-based raw holds, which decides what in it can
/// name a place.
#[derive(Clone, Copy, PartialEq)]
enum Maker {
    Nikon,
    Canon,
    Sony,
    Pentax,
    Samsung,
    Olympus,
}

fn raw_maker(ext: &str) -> Option<Maker> {
    Some(match ext {
        "nef" | "nrw" => Maker::Nikon,
        "cr2" => Maker::Canon,
        // ARQ is a pixel-shift ARW stack, laid out as one.
        "arw" | "arq" | "sr2" | "srf" => Maker::Sony,
        "pef" => Maker::Pentax,
        "srw" => Maker::Samsung,
        "orf" | "ori" => Maker::Olympus,
        _ => return None,
    })
}

fn strip_raw(ext: &str, mut d: Vec<u8>) -> Result<Vec<u8>, String> {
    if ext == "cr3" {
        strip_cr3(&mut d)?;
    } else if let Some(maker) = raw_maker(ext) {
        strip_raw_tiff(&mut d, maker)?;
    } else if ext == "raw" && !RAW_MAGICS.iter().any(|m| d.starts_with(m)) && content_of(&d).is_none() {
        // Many tools name a byte dump .raw; a camera's, or any photo or
        // video under that name, is not one.
        return Ok(d);
    } else {
        return Err(format!("a .{ext} raw this cannot clean"));
    }
    if metadata_left(&d) {
        return Err("metadata where the raw clean does not look".into());
    }
    Ok(d)
}

/// How an Exif block (any byte after its "Exif\0"), an XMP packet (UTF-8 or,
/// read from its '<', UTF-16 in either order; or, under any prefixes, the
/// namespaces it declares), bare RDF and Photoshop's IPTC block or resource
/// start. A cleaned raw still holding one keeps metadata
/// where the clean does not look (a preview inside a maker note, a private
/// tag), so it is refused. Bare IPTC records and JPEG comments are too short
/// to tell from picture data.
const METADATA_MARKS: &[&[u8]] = &[
    b"Exif\0",
    b"<x:xmpmeta",
    b"adobe:ns:meta/",
    b"http://www.w3.org/1999/02/22-rdf-syntax-ns#",
    b"<?xpacket",
    b"<\0?\0x\0p\0a\0c\0k\0e\0t",
    b"<rdf:RDF",
    b"http://ns.adobe.com/xap/1.0/",
    b"Photoshop 3.0\0",
    b"8BIM\x04\x04",
];

fn metadata_left(d: &[u8]) -> bool {
    d.iter()
        .enumerate()
        .any(|(i, b)| matches!(b, b'E' | b'<' | b'a' | b'h' | b'P' | b'8') && METADATA_MARKS.iter().any(|m| d[i..].starts_with(m)))
}

/// Tags outside a raw's GPS IFD that can name a place and take no part in
/// rendering it: the description and the other free text an editor fills
/// (document and page name, host computer, Exif 3.0 title, photographer and
/// editor), XMP, IPTC, Photoshop data, GeoTIFF, the Exif user comment and
/// Windows' title, comment, author, keywords, subject.
const RAW_PLACE_TAGS: &[u16] = &[
    0x010D, 0x010E, 0x011D, 0x013C, 0x02BC, 0x830E, 0x83BB, 0x8480, 0x8482, 0x85D8, 0x8649, 0x87AF, 0x87B0, 0x87B1,
    0x9286, 0x9C9B, 0x9C9C, 0x9C9D, 0x9C9E, 0x9C9F, 0xA436, 0xA437, 0xA438,
];
/// Tags outside the maker note that say who took a raw and when, which a
/// sent photo of any other kind loses too and no raw decoder reads: the
/// times, sub-seconds and time zone offsets, artist, copyright and owner
/// names, body, camera and lens serial numbers, image id and number, image
/// history, and the original file name (Adobe and DNG tags included).
const RAW_IDENTITY_TAGS: &[u16] = &[
    0x0132, 0x013B, 0x8298, 0x882A, 0x9003, 0x9004, 0x9010, 0x9011, 0x9012, 0x9211, 0x9213, 0x9290, 0x9291, 0x9292,
    0xA420, 0xA430, 0xA431, 0xA435, 0xC62F, 0xC68B, 0xFDE8, 0xFDE9, 0xFE4C,
];
const MAKE: u16 = 0x010F;
const EXIF_IFD: u16 = 0x8769;
const GPS_IFD: u16 = 0x8825;
const INTEROP_IFD: u16 = 0xA005;
const MAKER_NOTE: u16 = 0x927C;
/// A Nikon maker note's LocationInfo (place name, country, POI level) and
/// barometer reading (altitude).
const NIKON_PLACE_TAGS: &[u16] = &[0x0039, 0x00C3];
/// A Samsung maker note's LocalLocationName and LocationName.
const SAMSUNG_PLACE_TAGS: &[u16] = &[0x0030, 0x0031];

#[derive(Clone, Copy, PartialEq)]
enum RawIfd {
    Page,
    Exif,
    Gps,
}

/// Removes a TIFF-based raw's location, and who took it and when, in place
/// and keeps everything else: its maker note and private tags hold the
/// curves, white balance and black levels it renders with, which
/// [`strip_tiff`]'s whole clean would zero. Every GPS IFD becomes empty, the
/// place and identity tags' values become zero, Nikon and Olympus maker
/// notes lose their place tags, and a JPEG inside loses its own Exif, XMP
/// and comments. Nothing moves. A maker note other than the one the
/// format's maker writes, or one this cannot read, is refused.
fn strip_raw_tiff(d: &mut [u8], maker: Maker) -> Result<(), String> {
    let le = match d.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        Some(b"IIRO" | b"IIRS") if maker == Maker::Olympus => true,
        Some(b"MMOR") if maker == Maker::Olympus => false,
        _ => return Err("not a TIFF-based raw".into()),
    };
    let t = Tiff { d: &*d, le };
    let ifds = walk_ifds(t, RawIfd::Page, |kind, tag| match (kind, tag) {
        (RawIfd::Gps, _) => None,
        (_, GPS_IFD) => Some(RawIfd::Gps),
        (_, EXIF_IFD | INTEROP_IFD) => Some(RawIfd::Exif),
        (RawIfd::Page, SUB_IFDS) => Some(RawIfd::Page),
        _ => None,
    })?;
    let make = raw_make(t)?;
    let mut budget = Budget::for_file(d.len());
    let mut blank = ByteSet::new(d.len());
    for (&ifd, &(end, kind)) in &ifds {
        if kind == RawIfd::Gps {
            blank.add(ifd..end);
        }
        let mut compression = 1;
        let mut data: [Option<Entry>; 6] = Default::default();
        for k in 0..t.entries(ifd)? {
            let e = t.entry(ifd, k)?;
            if kind == RawIfd::Gps || RAW_PLACE_TAGS.contains(&e.tag) || RAW_IDENTITY_TAGS.contains(&e.tag) {
                blank_value(t, &e, 0, &mut blank, &mut budget)?;
                continue;
            }
            match e.tag {
                COMPRESSION => compression = t.number(&e, 0)?,
                MAKER_NOTE => maker_note(t, &e, maker, make, &mut blank, &mut budget)?,
                JPEG_TABLES => {
                    if let Value::At(r) = t.value(&e)? {
                        budget.charge(&embedded_jpeg(t.d, r, &mut blank)?)?;
                    }
                }
                _ => {}
            }
            if let Some(slot) = TIFF_DATA.iter().flat_map(|(o, l)| [*o, *l]).position(|tag| tag == e.tag) {
                data[slot] = Some(e);
            }
        }
        for (p, pair) in data.as_chunks::<2>().0.iter().enumerate() {
            let (Some(offsets), lengths) = (&pair[0], &pair[1]) else { continue };
            // Only a JPEG can carry metadata of its own; a raw picture stays as written.
            if p != 2 && !TIFF_JPEG.contains(&compression) {
                continue;
            }
            let lengths = lengths.as_ref().ok_or("picture data without its lengths")?;
            if offsets.count != lengths.count {
                return Err("picture offsets and lengths differ in number".into());
            }
            for e in [offsets, lengths] {
                if let Value::At(r) = t.value(e)? {
                    budget.charge(&r)?;
                }
            }
            for k in 0..offsets.count as usize {
                let (at, len) = (t.number(offsets, k)?, t.number(lengths, k)?);
                if at + len > d.len() as u64 {
                    return Err("picture data past the end".into());
                }
                budget.charge(&embedded_jpeg(t.d, at as usize..(at + len) as usize, &mut blank)?)?;
            }
        }
    }
    for (i, b) in d.iter_mut().enumerate() {
        if blank.has(i) {
            *b = 0;
        }
    }
    Ok(())
}

/// The make IFD0 names, empty without one.
fn raw_make<'a>(t: Tiff<'a>) -> Result<&'a [u8], String> {
    let ifd = t.u32(4)? as usize;
    for k in 0..t.entries(ifd)? {
        let e = t.entry(ifd, k)?;
        if e.tag == MAKE {
            return Ok(match t.value(&e)? {
                Value::At(r) => &t.d[r],
                Value::Inline => &t.d[e.at + 8..e.at + 8 + (e.count as usize).min(4)],
                Value::Unknown => &[],
            });
        }
    }
    Ok(&[])
}

/// Marks the value of entry `e` of a TIFF that starts `base` bytes into the file.
fn blank_value(t: Tiff, e: &Entry, base: usize, blank: &mut ByteSet, budget: &mut Budget) -> Result<(), String> {
    let r = match t.value(e)? {
        Value::Inline => e.at + 8..e.at + 12,
        Value::At(r) => r,
        Value::Unknown => return Err("a place tag of an unknown type".into()),
    };
    budget.charge(&r)?;
    blank.add(base + r.start..base + r.end);
    Ok(())
}

/// Judges a raw's maker note and marks what in it names a place. Canon,
/// Sony and Pentax notes name none (Canon and Pentax keep only the world
/// clock's city, at time zone grain, as Exif keeps a time offset), so they
/// stay whole; Nikon and Olympus notes lose their place and altitude tags; a
/// Samsung note naming a place is refused, because where its values sit
/// varies by model.
fn maker_note(t: Tiff, e: &Entry, maker: Maker, make: &[u8], blank: &mut ByteSet, budget: &mut Budget) -> Result<(), String> {
    let r = match t.value(e)? {
        Value::At(r) => r,
        Value::Inline => return Ok(()),
        Value::Unknown => return Err("a maker note of an unknown type".into()),
    };
    let note = &t.d[r.clone()];
    let made_by = |name: &[u8]| make.get(..name.len()).is_some_and(|m| m.eq_ignore_ascii_case(name));
    match maker {
        Maker::Canon if made_by(b"Canon") => Ok(()),
        Maker::Sony if made_by(b"SONY") => Ok(()),
        Maker::Pentax if note.starts_with(b"AOC\0") || note.starts_with(b"PENTAX \0") => Ok(()),
        Maker::Olympus => olympus_note(note, r.start, blank, budget),
        Maker::Nikon if note.starts_with(b"Nikon\0\x02") => {
            // A TIFF of its own ten bytes in, its offsets counted from there.
            let base = r.start + 10;
            let inner = t.d.get(base..r.end).ok_or("a Nikon maker note cut short")?;
            let le = match inner.get(..4) {
                Some(b"II*\0") => true,
                Some(b"MM\0*") => false,
                _ => return Err("a Nikon maker note that is no TIFF".into()),
            };
            let inner = Tiff { d: inner, le };
            for e in note_entries(inner, inner.u32(4)? as usize, base, NIKON_PLACE_TAGS, budget)? {
                blank_value(inner, &e, base, blank, budget)?;
            }
            Ok(())
        }
        Maker::Samsung if made_by(b"SAMSUNG") => {
            // An IFD at the note's start, in the file's byte order.
            match note_entries(Tiff { d: note, le: t.le }, 0, r.start, SAMSUNG_PLACE_TAGS, budget)?.is_empty() {
                true => Ok(()),
                false => Err("a Samsung maker note naming a place".into()),
            }
        }
        _ => Err("a maker note this cannot vouch for".into()),
    }
}

/// An Olympus maker note's camera settings: the manometer's pressure and
/// its altitude or depth reading.
const OLYMPUS_SETTINGS: u16 = 0x2020;
const OLYMPUS_PLACE_TAGS: &[u16] = &[0x0900, 0x0901];

/// An Olympus note, which starts `base` bytes into the file, loses its
/// manometer readings. The "OLYMPUS\0" and "OM SYSTEM\0" notes count their
/// offsets from the note's start, so where a value sits is certain; the old
/// "OLYMP\0" note predates the manometer cameras and stays whole.
fn olympus_note(note: &[u8], base: usize, blank: &mut ByteSet, budget: &mut Budget) -> Result<(), String> {
    let (start, order) = if note.starts_with(b"OLYMPUS\0") {
        (12, 8)
    } else if note.starts_with(b"OM SYSTEM\0") {
        (16, 12)
    } else if note.starts_with(b"OLYMP\0") {
        return Ok(());
    } else {
        return Err("a maker note this cannot vouch for".into());
    };
    let le = match note.get(order..order + 2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Err("an Olympus maker note of no byte order".into()),
    };
    let t = Tiff { d: note, le };
    for s in note_entries(t, start, base, &[OLYMPUS_SETTINGS], budget)? {
        // The settings as their own IFD; older cameras store them inside a
        // block, where the base of their values is not certain.
        let (table, certain) = match (s.kind, s.count, t.value(&s)?) {
            (4 | 13, 1, _) => (t.u32(s.at + 8)? as usize, true),
            (7, _, Value::At(r)) => (r.start, false),
            _ => return Err("Olympus camera settings this cannot read".into()),
        };
        for e in note_entries(t, table, base, OLYMPUS_PLACE_TAGS, budget)? {
            if !certain {
                return Err("an Olympus manometer reading this cannot place".into());
            }
            blank_value(t, &e, base, blank, budget)?;
        }
    }
    Ok(())
}

/// The entries of the IFD at `ifd` of a maker note's TIFF, which starts
/// `base` bytes into the file, whose tags are in `tags`. The table must lie
/// inside the note, and is charged to `budget`: notes may share bytes.
fn note_entries(t: Tiff, ifd: usize, base: usize, tags: &[u16], budget: &mut Budget) -> Result<Vec<Entry>, String> {
    let n = t.entries(ifd)?;
    let end = ifd.checked_add(2 + 12 * n).filter(|e| *e <= t.d.len()).ok_or("a maker note IFD past its end")?;
    budget.charge(&(base + ifd..base + end))?;
    (0..n).map(|k| t.entry(ifd, k)).filter(|e| e.as_ref().map_or(true, |e| tags.contains(&e.tag))).collect()
}

/// Canon's metadata box in a CR3's `moov`.
const CR3_CANON: [u8; 16] = [0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48];
/// The `uuid` box holding an XMP packet, in a CR3 or a movie.
pub(crate) const XMP_UUID: [u8; 16] = [0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC];

/// Removes a CR3's location in place: its GPS box (CMT4) becomes an empty
/// GPS IFD, its IFD0 and Exif boxes (CMT1, CMT2) take the TIFF raw clean and
/// its XMP box becomes padding. The maker note box (CMT3), the previews and
/// the raw data stay whole; nothing moves.
fn strip_cr3(d: &mut [u8]) -> Result<(), String> {
    let top = boxes(d, 0..d.len(), true)?;
    match top.get(0) {
        Some(b) if &b.kind == b"ftyp" && d.get(b.body..b.body + 4) == Some(b"crx ") => {}
        _ => return Err("not a CR3".into()),
    }
    let mut canon = 0;
    for b in top.iter() {
        if &b.kind == b"moov" {
            for c in boxes(d, b.body..b.end, false)?.iter() {
                if &c.kind == b"uuid" && d[c.fields..c.body] == CR3_CANON {
                    canon += 1;
                    strip_cr3_metadata(d, &c)?;
                }
            }
        } else if &b.kind == b"uuid" && d[b.fields..b.body] == XMP_UUID {
            to_free(d, &b);
        }
    }
    if canon == 1 { Ok(()) } else { Err("a CR3 without its one Canon metadata box".into()) }
}

fn strip_cr3_metadata(d: &mut [u8], uuid: &Bx) -> Result<(), String> {
    for c in boxes(d, uuid.body..uuid.end, false)?.iter() {
        let body = &mut d[c.body..c.end];
        match &c.kind {
            b"CMT1" | b"CMT2" => strip_raw_tiff(body, Maker::Canon)?,
            b"CMT4" => empty_gps(body)?,
            _ => {}
        }
    }
    Ok(())
}

/// Leaves a CR3's GPS TIFF as its header and one empty IFD.
fn empty_gps(t: &mut [u8]) -> Result<(), String> {
    let le = match t.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return Err("a GPS box that is no TIFF".into()),
    };
    if t.len() < 14 {
        return Err("a GPS box too short for an IFD".into());
    }
    t[4..].fill(0);
    t[4..8].copy_from_slice(&if le { 8u32.to_le_bytes() } else { 8u32.to_be_bytes() });
    Ok(())
}

// ── JPEG XL ─────────────────────────────────────────────────────────────────

pub(crate) const JXL_SIGNATURE: &[u8] = b"\0\0\0\x0CJXL \r\n\x87\n";
/// Boxes a JPEG XL keeps: the codestream, its index, level and gain map. Exif,
/// XMP, JUMBF, compressed boxes and JPEG reconstruction data go.
const JXL_KEEP: &[&[u8; 4]] = &[b"JXL ", b"ftyp", b"jxll", b"jxlc", b"jxlp", b"jxli", b"jhgm"];

fn strip_jxl(d: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(d.len());
    let mut i = 0;
    while i < d.len() {
        let size = be32(d, i)? as u64;
        let kind = d.get(i + 4..i + 8).ok_or("truncated box")?;
        let (head, len) = match size {
            0 => (8, (d.len() - i) as u64),
            1 => (16, be_sized(d, i + 8, 8)?),
            n => (8, n),
        };
        if len < head {
            return Err("a box shorter than its header".into());
        }
        let end = (i as u64).checked_add(len).filter(|e| *e <= d.len() as u64).ok_or("JPEG XL box overruns the file")?;
        if JXL_KEEP.iter().any(|k| k.as_slice() == kind) {
            out.extend_from_slice(&d[i..end as usize]);
        }
        i = end as usize;
    }
    Ok(out)
}

// ── Photoshop ───────────────────────────────────────────────────────────────

/// Image resources a PSD keeps: resolution, channels, colour, guides, paths and
/// layer groups. File info, Exif, XMP, IPTC, thumbnails, URLs, print and
/// plug-in data and the save path go.
fn psd_keeps(id: u16) -> bool {
    matches!(
        id,
        0x03ED..=0x03EF
            | 0x03F2
            | 0x0400
            | 0x0402
            | 0x0408
            | 0x040D
            | 0x040F
            | 0x0411
            | 0x0412
            | 0x0414..=0x0417
            | 0x0419
            | 0x041D
            | 0x0428
            | 0x0429
            | 0x042D
            | 0x0430
            | 0x0435
            | 0x07D0..=0x0BB5
            | 0x0BB7
    )
}

/// Layer blocks that embed or link another file, which keeps its own metadata.
const PSD_LINKED: &[&[u8; 4]] = &[b"lnk2", b"lnk3", b"lnkD", b"lnkE", b"SoLd", b"SoLE", b"PlLd", b"plLd"];

/// A Photoshop document (version 1) or large document (PSB, version 2, whose
/// layer section takes an 8-byte length).
fn strip_psd(d: &[u8]) -> Result<Vec<u8>, String> {
    let layer_len = match be16(d, 4)? {
        1 => 4,
        2 => 8,
        _ => return Err("an unknown Photoshop version".into()),
    };
    let res_at = 30usize.checked_add(be32(d, 26)? as usize).ok_or("truncated")?;
    let res_len = be32(d, res_at)? as usize;
    let res_end = res_at.checked_add(4).and_then(|a| a.checked_add(res_len)).filter(|e| *e <= d.len()).ok_or("resources overrun the file")?;
    let mut kept = Vec::new();
    let mut i = res_at + 4;
    while i < res_end {
        let id = be16(d, i + 4)?;
        let name = 1 + *d.get(i + 6).ok_or("truncated resource")? as usize;
        let size_at = i + 6 + name + (name & 1);
        let size = be32(d, size_at)? as usize;
        let end = (size_at + 4).checked_add(size).filter(|e| *e <= res_end).ok_or("resource overruns the file")?;
        let end = (end + (size & 1)).min(res_end);
        if psd_keeps(id) {
            kept.extend_from_slice(&d[i..end]);
        }
        i = end;
    }
    let layers_len = usize::try_from(be_sized(d, res_end, layer_len)?).map_err(|_| "layers overrun the file")?;
    let layers = (res_end + layer_len).checked_add(layers_len).and_then(|e| d.get(res_end + layer_len..e)).ok_or("layers overrun the file")?;
    let linked = layers.windows(8).any(|w| matches!(&w[..4], b"8BIM" | b"8B64") && PSD_LINKED.iter().any(|k| &w[4..] == k.as_slice()));
    if linked {
        return Err("a layer embeds or links another file".into());
    }
    let len = u32::try_from(kept.len()).map_err(|_| "resources too large")?;
    Ok([&d[..res_at], &len.to_be_bytes(), &kept, &d[res_end..]].concat())
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Media built byte by byte, each carrying a location where its format
    //! keeps one.

    /// The coordinates every fixture hides.
    pub(crate) const LOCATION: &[u8] = b"+37.7749-122.4194";

    pub(crate) fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    pub(crate) fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[version, 0, 0, 0][..], body].concat())
    }

    /// The creation and modification time every fixture's movie headers carry.
    pub(crate) const STAMP: [u8; 4] = [0xE1, 0x23, 0x45, 0x67];

    /// The creation and modification time bytes of every `mvhd`, `tkhd` and
    /// `mdhd` in `d`, found by their names (fixtures hold them nowhere else).
    pub(crate) fn header_times(d: &[u8]) -> Vec<std::ops::Range<usize>> {
        let mut out = Vec::new();
        for kind in [b"mvhd", b"tkhd", b"mdhd"] {
            for (i, _) in d.windows(4).enumerate().filter(|(_, w)| w == kind) {
                let span = if d[i + 4] == 1 { 16 } else { 8 };
                out.push(i + 8..i + 8 + span);
            }
        }
        out
    }

    /// `d` with every header time zeroed: what the strip leaves of a movie
    /// that holds nothing else to remove.
    pub(crate) fn undated(d: &[u8]) -> Vec<u8> {
        let mut out = d.to_vec();
        for r in header_times(d) {
            out[r].fill(0);
        }
        out
    }

    /// The day every dated sound fixture's text dates name.
    pub(crate) const DAY: &[u8] = b"2026-06-01";

    /// `extra` put at the end of the box `path` names (outermost first, each the
    /// first of its kind directly inside the one before; none = the file's end),
    /// every size on the way grown to hold it.
    pub(crate) fn put_in(d: &[u8], path: &[&[u8; 4]], extra: &[u8]) -> Vec<u8> {
        let mut spans: Vec<std::ops::Range<usize>> = Vec::new();
        for kind in path {
            let mut at = spans.last().map_or(0, |s| s.start + 8);
            while d[at + 4..at + 8] != **kind {
                at += u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
            }
            spans.push(at..at + u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize);
        }
        let end = spans.last().map_or(d.len(), |s| s.end);
        let mut out = [&d[..end], extra, &d[end..]].concat();
        for r in spans {
            out[r.start..r.start + 4].copy_from_slice(&((r.len() + extra.len()) as u32).to_be_bytes());
        }
        out
    }

    /// `b` as the strip frees it: `free` padding of the same size.
    pub(crate) fn freed(b: &[u8]) -> Vec<u8> {
        [&b[..4], b"free", &vec![0; b.len() - 8]].concat()
    }

    /// A box, its name in failures, and the paths ([`put_in`]) it is tried at.
    pub(crate) type DateBox = (&'static str, Vec<u8>, Vec<Vec<&'static [u8; 4]>>);

    /// Boxes that name when a recording was made, each with where a sound's
    /// walk looks for it: QuickTime's `date` and `©day`, 3GPP's `yrrc`, an
    /// XMP packet, a producer's wall clock.
    pub(crate) fn date_boxes() -> Vec<DateBox> {
        let user_data = || vec![vec![b"moov", b"udta"], vec![b"moov", b"trak", b"udta"], vec![b"udta"]];
        let text = |kind: &[u8; 4]| bx(kind, &[&[0, 10, 0x55, 0xC4][..], DAY].concat());
        let xmp = [&super::XMP_UUID[..], b"<xmp:CreateDate>", DAY].concat();
        let prft = full(b"prft", 1, &[&[0, 0, 0, 1][..], &[0xEE; 8], &[0; 8]].concat());
        vec![
            ("date", text(b"date"), user_data()),
            ("\u{A9}day", text(b"\xA9day"), user_data()),
            ("yrrc", full(b"yrrc", 0, &2026u16.to_be_bytes()), user_data()),
            ("xmp", bx(b"uuid", &xmp), vec![vec![], vec![b"moov"], vec![b"moov", b"trak"]]),
            ("prft", prft, vec![vec![]]),
        ]
    }

    /// A tagged sound with empty user data in its first track and at its end,
    /// so every place [`date_boxes`] names is there.
    pub(crate) fn sound_with_user_data() -> Vec<u8> {
        let song = put_in(&sound_with_tags(b"M4A ", false), &[b"moov", b"trak"], &bx(b"udta", &[]));
        [song, bx(b"udta", &[])].concat()
    }

    fn track(id: u8, handler: &[u8; 4], sample_offset: u32, sample_len: u32) -> Vec<u8> {
        let tkhd = full(b"tkhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0, id], &[0; 68]].concat());
        let mdhd = full(b"mdhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0x03, 0xE8, 0, 0, 0x03, 0xE8, 0x55, 0xC4, 0, 0]].concat());
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], handler, &[0; 12], b"Handler\0"].concat());
        let stsd = full(b"stsd", 0, &[0, 0, 0, 0]);
        let stsc = full(b"stsc", 0, &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
        let stsz = full(b"stsz", 0, &[&[0u8; 4][..], &[0, 0, 0, 1], &sample_len.to_be_bytes()].concat());
        let stco = full(b"stco", 0, &[&[0, 0, 0, 1][..], &sample_offset.to_be_bytes()].concat());
        let stbl = bx(b"stbl", &[stsd, stsc, stsz, stco].concat());
        let minf = bx(b"minf", &stbl);
        let mdia = bx(b"mdia", &[mdhd, hdlr, minf].concat());
        bx(b"trak", &[tkhd, mdia].concat())
    }

    /// An mp4 the way a phone writes one: a video track, a timed GPS track,
    /// Android's `©xyz` in `udta` and Apple's ISO 6709 key in `meta`.
    pub(crate) fn mp4_with_location() -> Vec<u8> {
        mp4_with_location_padded(0)
    }

    /// [`mp4_with_location`] whose `mdat` claims `pad` more zero bytes at its
    /// end; the bytes returned stop before them (the large send pass's videos).
    pub(crate) fn mp4_with_location_padded(pad: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
        let video = b"VIDEO-SAMPLE-BYTES".to_vec();
        let gps = [b"GPS ".as_slice(), LOCATION].concat();
        let moov = |video_at: u32, gps_at: u32| {
            let mvhd = full(b"mvhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0x03, 0xE8, 0, 0, 0x03, 0xE8], &[0; 80]].concat());
            let xyz = bx(b"\xA9xyz", &[&[0, LOCATION.len() as u8 + 1, 0x15, 0xC7][..], LOCATION, b"/"].concat());
            let udta = bx(b"udta", &xyz);
            let keys = full(b"keys", 0, &[&[0, 0, 0, 1][..], &bx(b"mdta", b"com.apple.quicktime.location.ISO6709")].concat());
            let ilst = bx(b"ilst", &bx(&[0, 0, 0, 1], &bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], LOCATION].concat())));
            let meta = full(b"meta", 0, &[full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat()), keys, ilst].concat());
            bx(
                b"moov",
                &[mvhd, track(1, b"vide", video_at, video.len() as u32), track(2, b"meta", gps_at, gps.len() as u32), udta, meta]
                    .concat(),
            )
        };
        let head = ftyp.len() + moov(0, 0).len() + 8;
        let mut mdat = bx(b"mdat", &[video.as_slice(), &gps].concat());
        let size = mdat.len() as u32 + pad;
        mdat[..4].copy_from_slice(&size.to_be_bytes());
        [ftyp, moov(head as u32, (head + video.len()) as u32), mdat].concat()
    }

    /// The title every tagged sound fixture carries.
    pub(crate) const SONG_TITLE: &[u8] = b"SECRET-SONG-TITLE";

    /// A movie of sound alone, as a music app writes one under `brand`: a sound
    /// track, a chapter title track and iTunes tags (title, cover). `located`
    /// adds a recorder's `©xyz` and QuickTime key list (location, model,
    /// title).
    pub(crate) fn sound_with_tags(brand: &[u8; 4], located: bool) -> Vec<u8> {
        let ftyp = bx(b"ftyp", &[&brand[..], &[0, 0, 2, 0], b"isomM4A "].concat());
        let audio = b"AAC-FRAME-BYTES".to_vec();
        let data = |v: &[u8]| bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], v].concat());
        let moov = |at: u32| {
            let mvhd = full(b"mvhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0x03, 0xE8, 0, 0, 0x03, 0xE8], &[0; 80]].concat());
            let ilst = bx(b"ilst", &[bx(b"\xA9nam", &data(SONG_TITLE)), bx(b"covr", &data(b"\xFF\xD8\xFF\xE0COVER"))].concat());
            let tags = full(b"meta", 0, &[full(b"hdlr", 0, &[&[0u8; 4][..], b"mdir", b"appl", &[0; 9]].concat()), ilst].concat());
            let mut udta = tags;
            let mut extra = Vec::new();
            if located {
                udta.extend(bx(b"\xA9xyz", &[&[0, LOCATION.len() as u8 + 1, 0x15, 0xC7][..], LOCATION, b"/"].concat()));
                let key = |name: &[u8]| bx(b"mdta", name);
                let keys = full(
                    b"keys",
                    0,
                    &[&[0, 0, 0, 3][..], &key(b"com.apple.quicktime.location.ISO6709"), &key(b"com.apple.quicktime.model"), &key(b"title")]
                        .concat(),
                );
                let item = |k: u32, v: &[u8]| bx(&k.to_be_bytes(), &data(v));
                let ilst = bx(b"ilst", &[item(1, LOCATION), item(2, b"PHONE-MODEL"), item(3, SONG_TITLE)].concat());
                extra = full(b"meta", 0, &[full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat()), keys, ilst].concat());
            }
            let tracks = [track(1, b"soun", at, audio.len() as u32), track(2, b"text", at, 0)].concat();
            bx(b"moov", &[mvhd, tracks, bx(b"udta", &udta), extra].concat())
        };
        let head = ftyp.len() + moov(0).len() + 8;
        [ftyp, moov(head as u32), bx(b"mdat", &audio)].concat()
    }

    pub(crate) fn ebml(id: &[u8], body: &[u8]) -> Vec<u8> {
        assert!(body.len() < 0x3FFF);
        [id, &[0x40 | (body.len() >> 8) as u8, body.len() as u8], body].concat()
    }

    /// A WebM written the way a recorder streams one: Segment and Cluster of
    /// unknown size, then Tags carrying a location.
    pub(crate) fn webm_with_location() -> Vec<u8> {
        let header = ebml(&[0x1A, 0x45, 0xDF, 0xA3], &ebml(&[0x42, 0x82], b"webm"));
        let info = ebml(&[0x15, 0x49, 0xA9, 0x66], &[ebml(&[0x44, 0x61], &[1, 2, 3, 4, 5, 6, 7, 8]), ebml(&[0x7B, 0xA9], b"Holiday")].concat());
        let tracks = ebml(&[0x16, 0x54, 0xAE, 0x6B], &ebml(&[0xAE], &ebml(&[0xD7], &[1])));
        let cluster = [
            &[0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF][..],
            &ebml(&[0xE7], &[0]),
            &ebml(&[0xA3], b"\x81\0\0\x80FRAME"),
        ]
        .concat();
        let tag = ebml(&[0x73, 0x73], &ebml(&[0x67, 0xC8], &[ebml(&[0x45, 0xA3], b"LOCATION"), ebml(&[0x44, 0x87], LOCATION)].concat()));
        let tags = ebml(&[0x12, 0x54, 0xC3, 0x67], &tag);
        let segment = [&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF][..], &info, &tracks, &cluster, &tags].concat();
        [header, segment].concat()
    }

    fn riff(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        if body.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    pub(crate) fn avi_with_location() -> Vec<u8> {
        let hdrl = riff(b"LIST", &[b"hdrl".as_slice(), &riff(b"avih", &[0; 56]), &riff(b"IDIT", b"Mon Oct 04 12:00:00 2026\n")].concat());
        let info = riff(b"LIST", &[b"INFO".as_slice(), &riff(b"ICMT", LOCATION)].concat());
        let movi = riff(b"LIST", &[b"movi".as_slice(), &riff(b"00dc", b"FRAME")].concat());
        riff(b"RIFF", &[b"AVI ".as_slice(), &hdrl, &info, &movi].concat())
    }

    /// A TIFF block with an orientation and a GPS IFD holding a latitude.
    pub(crate) fn exif_with_gps(orientation: u16) -> Vec<u8> {
        let mut t = b"II\x2A\0\x08\0\0\0".to_vec();
        // IFD0: orientation and the GPS pointer.
        t.extend_from_slice(&2u16.to_le_bytes());
        t.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0]);
        t.extend_from_slice(&orientation.to_le_bytes());
        t.extend_from_slice(&[0, 0]);
        t.extend_from_slice(&[0x25, 0x88, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]);
        t.extend_from_slice(&[0, 0, 0, 0]);
        // GPS IFD at 38: GPSLatitudeRef "N" and the coordinates as ASCII.
        t.extend_from_slice(&2u16.to_le_bytes());
        t.extend_from_slice(&[0x01, 0x00, 2, 0, 2, 0, 0, 0, b'N', 0, 0, 0]);
        t.extend_from_slice(&[0x1B, 0x00, 2, 0, LOCATION.len() as u8, 0, 0, 0, 68, 0, 0, 0]);
        t.extend_from_slice(&[0, 0, 0, 0]);
        t.extend_from_slice(LOCATION);
        t
    }

    pub(crate) fn jpeg_with_gps(orientation: u16) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(16, 8, image::Rgb([200, 40, 40]));
        let mut plain = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut plain).encode_image(&img).expect("encode jpeg");
        let exif = [b"Exif\0\0".as_slice(), &exif_with_gps(orientation)].concat();
        let xmp = [b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta><exif:GPSLatitude>".as_slice(), LOCATION, b"</exif:GPSLatitude></x:xmpmeta>"].concat();
        let comment = [b"shot at ".as_slice(), LOCATION].concat();
        let seg = |m: u8, p: &[u8]| [&[0xFF, m][..], &((p.len() + 2) as u16).to_be_bytes(), p].concat();
        let trailing_picture = [&[0xFF, 0xD8][..], &seg(0xE1, &exif), &[0xFF, 0xD9]].concat();
        [&plain[..2], &seg(0xE1, &exif), &seg(0xE1, &xmp), &seg(0xFE, &comment), &plain[2..], &trailing_picture].concat()
    }

    pub(crate) fn png_with_gps() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]));
        let mut plain = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut plain), image::ImageFormat::Png).expect("encode png");
        let chunk = |kind: &[u8; 4], body: &[u8]| {
            let mut v = (body.len() as u32).to_be_bytes().to_vec();
            v.extend_from_slice(kind);
            v.extend_from_slice(body);
            v.extend_from_slice(&[0, 0, 0, 0]);
            v
        };
        // After IHDR (8 + 25 bytes).
        let at = 33;
        [&plain[..at], &chunk(b"eXIf", &exif_with_gps(6)), &chunk(b"tEXt", &[b"Location\0".as_slice(), LOCATION].concat()), &plain[at..]].concat()
    }

    pub(crate) fn webp_with_gps(orientation: u16) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 8, 7, 255]));
        let mut simple = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut simple), image::ImageFormat::WebP).expect("encode webp");
        let chunk = |kind: &[u8; 4], body: &[u8]| {
            let mut v = kind.to_vec();
            v.extend_from_slice(&(body.len() as u32).to_le_bytes());
            v.extend_from_slice(body);
            if body.len() % 2 == 1 {
                v.push(0);
            }
            v
        };
        // VP8X: EXIF and XMP flags, 4x4 canvas (stored minus one, 24-bit).
        let vp8x = chunk(b"VP8X", &[0x0C, 0, 0, 0, 3, 0, 0, 3, 0, 0]);
        let body = [
            b"WEBP".as_slice(),
            &vp8x,
            &simple[12..],
            &chunk(b"EXIF", &exif_with_gps(orientation)),
            &chunk(b"XMP ", &[b"<x:xmpmeta>".as_slice(), LOCATION, b"</x:xmpmeta>"].concat()),
        ]
        .concat();
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// A HEIC skeleton: the picture item and an Exif item whose bytes sit in
    /// `mdat`, located by a version 1 `iloc`.
    pub(crate) fn heic_with_gps() -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        let exif = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif_with_gps(6)].concat();
        let picture = b"HEVC-PICTURE".to_vec();
        let meta = |pic_at: u32, exif_at: u32| {
            let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"pict", &[0; 13]].concat());
            let pitm = full(b"pitm", 0, &[0, 1]);
            let infe = |id: u8, t: &[u8; 4]| full(b"infe", 2, &[&[0, id, 0, 0][..], t, b"\0"].concat());
            let iinf = full(b"iinf", 0, &[&[0, 2][..], &infe(1, b"hvc1"), &infe(2, b"Exif")].concat());
            let item = |id: u8, at: u32, len: usize| {
                [&[0, id, 0, 0, 0, 0][..], &[0, 1], &at.to_be_bytes(), &(len as u32).to_be_bytes()].concat()
            };
            let iloc = full(b"iloc", 1, &[&[0x44, 0x00, 0, 2][..], &item(1, pic_at, picture.len()), &item(2, exif_at, exif.len())].concat());
            full(b"meta", 0, &[hdlr, pitm, iinf, iloc].concat())
        };
        let head = ftyp.len() + meta(0, 0).len() + 8;
        let mdat = bx(b"mdat", &[picture.as_slice(), &exif].concat());
        [ftyp, meta(head as u32, (head + picture.len()) as u32), mdat].concat()
    }

    /// A two-frame GIF with a loop count, an XMP packet and a comment holding
    /// the location, and a plain text extension the strip keeps.
    pub(crate) fn gif_with_location() -> Vec<u8> {
        let mut g = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xFF\xFF\xFF".to_vec();
        g.extend_from_slice(&[&[0x21, 0xFF, 11][..], b"NETSCAPE2.0", &[3, 1, 0, 0, 0]].concat());
        g.extend_from_slice(&[&[0x21, 0xFF, 11][..], b"XMP DataXMP", &[LOCATION.len() as u8], LOCATION, &[0]].concat());
        g.extend_from_slice(&[&[0x21, 0xFE, LOCATION.len() as u8][..], LOCATION, &[0]].concat());
        let frame = [0x21, 0xF9, 4, 0, 10, 0, 0, 0, 0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0];
        g.extend_from_slice(&frame);
        g.extend_from_slice(&[0x21, 0x01, 12, 0, 0, 0, 0, 1, 0, 1, 0, 1, 1, 0, 1, 3, b'h', b'i', b'!', 0]);
        g.extend_from_slice(&frame);
        g.push(0x3B);
        g
    }

    /// GIFs cut inside a last block the strip keeps: an unknown extension and
    /// the loop count, each claiming more bytes than are left (HOL-SEC-267).
    pub(crate) fn gifs_with_a_kept_block_past_the_end() -> [Vec<u8>; 2] {
        let gif = gif_with_location();
        let body = &gif[..gif.len() - 1];
        [
            [body, &[0x21, 0x01, 200, 1, 2, 3]].concat(),
            [body, &[0x21, 0xFF, 11], b"NETSCAPE2.0", &[200, 1, 0]].concat(),
        ]
    }

    /// An AVI whose header list holds another header list `depth` times over
    /// (HOL-SEC-268).
    pub(crate) fn avi_nested(depth: usize) -> Vec<u8> {
        let inner = riff(b"avih", &[0; 56]);
        let total = 12 + 12 * depth + inner.len();
        let mut v = Vec::with_capacity(total);
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&((total - 8) as u32).to_le_bytes());
        v.extend_from_slice(b"AVI ");
        for k in 0..depth {
            v.extend_from_slice(b"LIST");
            v.extend_from_slice(&((total - 12 * (k + 1) - 8) as u32).to_le_bytes());
            v.extend_from_slice(b"hdrl");
        }
        v.extend_from_slice(&inner);
        v
    }

    /// An mp4 whose timed GPS track has `runs` runs of empty chunks, every
    /// other one starting at the first of `chunks` chunks (HOL-SEC-269).
    pub(crate) fn mp4_with_empty_chunk_runs(runs: u32, chunks: u32) -> Vec<u8> {
        let mut stsc = runs.to_be_bytes().to_vec();
        for k in 0..runs {
            let first = if k % 2 == 0 { 1 } else { chunks + 1 };
            stsc.extend_from_slice(&first.to_be_bytes());
            stsc.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        }
        let stco = full(b"stco", 0, &[&chunks.to_be_bytes()[..], &vec![0u8; 4 * chunks as usize]].concat());
        let stbl = bx(b"stbl", &[full(b"stsz", 0, &[0u8; 8]), full(b"stsc", 0, &stsc), stco].concat());
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat());
        let trak = bx(b"trak", &bx(b"mdia", &[hdlr, bx(b"minf", &stbl)].concat()));
        [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &trak)].concat()
    }

    /// A HEIC whose `items` items (none of them the Exif item) each list
    /// 65535 extents written with no fields (HOL-SEC-269).
    pub(crate) fn heic_with_empty_extents(items: u16) -> Vec<u8> {
        let mut iloc = vec![0x00, 0x00];
        iloc.extend_from_slice(&items.to_be_bytes());
        for id in 0..items {
            iloc.extend_from_slice(&(id % 60_000 + 3).to_be_bytes());
            iloc.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        }
        let infe = full(b"infe", 2, &[&[0, 2, 0, 0][..], b"Exif", b"\0"].concat());
        let iinf = full(b"iinf", 0, &[&[0, 1][..], &infe].concat());
        let meta = full(b"meta", 0, &[iinf, full(b"iloc", 0, &iloc)].concat());
        [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), meta].concat()
    }

    /// A HEIC with `ids` Exif items and `items` other items of `extents`
    /// extents each, located by a version 2 `iloc` (HOL-SEC-269).
    pub(crate) fn heic_with_many_exif_items(ids: u16, items: u32, extents: u16) -> Vec<u8> {
        let mut infes = ids.to_be_bytes().to_vec();
        for id in 1..=ids {
            infes.extend_from_slice(&full(b"infe", 2, &[&id.to_be_bytes()[..], &[0, 0], b"Exif", b"\0"].concat()));
        }
        let mut iloc = vec![0x04, 0x00];
        iloc.extend_from_slice(&items.to_be_bytes());
        for k in 0..items {
            iloc.extend_from_slice(&(100_000 + k).to_be_bytes());
            iloc.extend_from_slice(&[0, 0, 0, 0]);
            iloc.extend_from_slice(&extents.to_be_bytes());
            iloc.extend_from_slice(&[0, 0, 0, 1].repeat(extents as usize));
        }
        let meta = full(b"meta", 0, &[full(b"iinf", 0, &infes), full(b"iloc", 2, &iloc)].concat());
        [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), meta].concat()
    }

    /// A WebP of nothing but `chunks` EXIF chunks, each a TIFF header whose
    /// first IFD claims 18761 entries (HOL-SEC-301).
    pub(crate) fn webp_with_many_exif_chunks(chunks: usize) -> Vec<u8> {
        let chunk = [b"EXIF".as_slice(), &8u32.to_le_bytes(), b"II*\0\0\0\0\0"].concat();
        let body = [b"WEBP".as_slice(), &chunk.repeat(chunks)].concat();
        [b"RIFF".as_slice(), &(body.len() as u32).to_le_bytes(), &body].concat()
    }

    /// An mp4 whose timed GPS track holds `samples` samples of one byte each,
    /// named by a fixed-size sample table (HOL-SEC-302).
    pub(crate) fn mp4_with_one_byte_samples(samples: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0");
        let at = ftyp.len() as u32 + 8;
        let stsz = full(b"stsz", 0, &[1u32.to_be_bytes(), samples.to_be_bytes()].concat());
        let stsc = full(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), samples.to_be_bytes(), 1u32.to_be_bytes()].concat());
        let stco = full(b"stco", 0, &[1u32.to_be_bytes(), at.to_be_bytes()].concat());
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat());
        let trak = bx(b"trak", &bx(b"mdia", &[hdlr, bx(b"minf", &bx(b"stbl", &[stsz, stsc, stco].concat()))].concat()));
        [ftyp, bx(b"mdat", &vec![7u8; samples as usize]), bx(b"moov", &trak)].concat()
    }

    /// The capture time `samsung_sef` names, in milliseconds.
    pub(crate) const SEF_TIME: &[u8] = b"1700000000123";

    /// Samsung's extended data box (`sefd`, HOL-SEC-309) laid out as an S22
    /// Ultra writes it: entries, then a `SEFH` directory and the `SEFT` mark.
    pub(crate) fn samsung_sef() -> Vec<u8> {
        let entries: [(&[u8; 2], &[u8], &[u8]); 4] = [
            (&[0x01, 0x0a], b"Image_UTC_Data", SEF_TIME),
            (&[0xa1, 0x0a], b"MCC_Data", b"001"),
            (&[0xa1, 0x0b], b"Original_Path_Hash_Key", b"639bc73b603a1e8360ba7e17a7833933/1"),
            (&[0x30, 0x0a], b"MotionPhoto_Data", b"mpv2"),
        ];
        let (mut body, mut dir) = (Vec::new(), Vec::new());
        let mut at = Vec::new();
        for (kind, name, value) in entries {
            at.push((kind, body.len()));
            body.extend([&[0, 0][..], kind, &(name.len() as u32).to_le_bytes(), name, value].concat());
        }
        let sefh = body.len();
        for (k, (kind, start)) in at.iter().enumerate() {
            let end = at.get(k + 1).map_or(sefh, |n| n.1);
            dir.extend([&[0, 0][..], &kind[..], &((sefh - start) as u32).to_le_bytes(), &((end - start) as u32).to_le_bytes()].concat());
        }
        let head = [b"SEFH".as_slice(), &107u32.to_le_bytes(), &(at.len() as u32).to_le_bytes()].concat();
        body.extend([&head[..], &dir, &((head.len() + dir.len() + 4) as u32).to_le_bytes(), b"SEFT"].concat());
        bx(b"sefd", &body)
    }

    /// A Samsung video: `mp4_with_location` closed by `samsung_sef`.
    pub(crate) fn samsung_mp4() -> Vec<u8> {
        [mp4_with_location(), samsung_sef()].concat()
    }

    /// Where `movie_with_items` keeps the `meta` naming its Exif and XMP.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum ItemsIn {
        Top,
        /// At the top, laid out as QuickTime does (no version and flags).
        QuickTimeTop,
        Moov,
        Trak,
        Mdia,
        /// In the track, whose handler then marks timed metadata.
        GpsTrak,
        /// A `meta` inside the movie's `udta`.
        Udta,
        /// A `meta` inside a top-level `udta`.
        UdtaTop,
        /// A `meta` inside a top-level `meco` (additional metadata).
        Meco,
    }

    /// The XMP packet `movie_with_items` hides beside its Exif.
    pub(crate) const XMP_PACKET: &[u8] = b"<x:xmpmeta xmlns:x='adobe:ns:meta/'>+37.7749-122.4194</x:xmpmeta>";

    /// The boxes of a HEIF image sequence after its `ftyp`, laid out from
    /// `base` in the file: a movie with one picture track, a `meta` (where
    /// `at` says) naming an Exif item and an XMP item, and an `mdat` holding a
    /// frame and both items' bytes, which `iloc` locates from the file's start
    /// (HOL-SEC-310).
    pub(crate) fn movie_with_items(base: usize, at: ItemsIn) -> Vec<u8> {
        let exif = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif_with_gps(1)].concat();
        let frame = b"HEVC-FRAME".to_vec();
        let build = |frame_at: u32, exif_at: u32, xmp_at: u32| {
            let infe = |id: u8, t: &[u8; 4], rest: &[u8]| full(b"infe", 2, &[&[0, id, 0, 0][..], t, b"\0", rest].concat());
            let iinf = full(b"iinf", 0, &[&[0, 2][..], &infe(1, b"Exif", b""), &infe(2, b"mime", b"application/rdf+xml\0")].concat());
            let item = |id: u8, at: u32, len: usize| [&[0, id, 0, 0, 0, 0][..], &[0, 1], &at.to_be_bytes(), &(len as u32).to_be_bytes()].concat();
            let iloc = full(b"iloc", 1, &[&[0x44, 0x00, 0, 2][..], &item(1, exif_at, exif.len()), &item(2, xmp_at, XMP_PACKET.len())].concat());
            let list = [full(b"hdlr", 0, &[&[0u8; 4][..], b"pict", &[0; 13]].concat()), iinf, iloc].concat();
            let meta = if matches!(at, ItemsIn::QuickTimeTop) { bx(b"meta", &list) } else { full(b"meta", 0, &list) };
            let here = |w: bool| if w { meta.clone() } else { Vec::new() };
            let (top, moov, trak, mdia, udta, meco) = (
                matches!(at, ItemsIn::Top | ItemsIn::QuickTimeTop),
                matches!(at, ItemsIn::Moov),
                matches!(at, ItemsIn::Trak | ItemsIn::GpsTrak),
                matches!(at, ItemsIn::Mdia),
                matches!(at, ItemsIn::Udta),
                matches!(at, ItemsIn::Meco),
            );
            let handler = if matches!(at, ItemsIn::GpsTrak) { b"meta" } else { b"pict" };
            let mdhd = full(b"mdhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0x03, 0xE8, 0, 0, 0, 1, 0x55, 0xC4, 0, 0]].concat());
            let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], handler, &[0; 12], b"Pictures\0"].concat());
            let tkhd = full(b"tkhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0, 1], &[0; 68]].concat());
            let stsc = full(b"stsc", 0, &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
            let stsz = full(b"stsz", 0, &[&[0u8; 4][..], &[0, 0, 0, 1], &(frame.len() as u32).to_be_bytes()].concat());
            let stco = full(b"stco", 0, &[&[0, 0, 0, 1][..], &frame_at.to_be_bytes()].concat());
            let minf = bx(b"minf", &bx(b"stbl", &[full(b"stsd", 0, &[0, 0, 0, 0]), stsc, stsz, stco].concat()));
            let trak_box = bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, here(mdia), minf].concat()), here(trak)].concat());
            let mvhd = full(b"mvhd", 0, &[&STAMP[..], &STAMP, &[0, 0, 0x03, 0xE8, 0, 0, 0, 1], &[0; 80]].concat());
            let udta_box = if udta { bx(b"udta", &meta) } else { Vec::new() };
            let moov_box = bx(b"moov", &[mvhd, trak_box, here(moov), udta_box].concat());
            let meco_box = if meco { bx(b"meco", &meta) } else { Vec::new() };
            let udta_top = if matches!(at, ItemsIn::UdtaTop) { bx(b"udta", &meta) } else { Vec::new() };
            [here(top), meco_box, udta_top, moov_box].concat()
        };
        let head = base + build(0, 0, 0).len() + 8;
        let mdat = bx(b"mdat", &[frame.as_slice(), &exif, XMP_PACKET].concat());
        [build(head as u32, (head + frame.len()) as u32, (head + frame.len() + exif.len()) as u32), mdat].concat()
    }

    /// A HEIF image sequence whose `meta` sits where `at` says.
    pub(crate) fn heif_sequence(at: ItemsIn) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"msf1\0\0\0\0msf1mif1");
        let rest = movie_with_items(ftyp.len(), at);
        [ftyp, rest].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    fn holds(d: &[u8], needle: &[u8]) -> bool {
        d.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn an_mp4_loses_its_location_and_keeps_every_offset() {
        let before = mp4_with_location();
        assert!(holds(&before, LOCATION));
        let after = strip_for_send("mp4", before.clone()).expect("a well formed mp4 strips");

        assert_eq!(after.len(), before.len(), "every byte keeps its position");
        assert!(!holds(&after, LOCATION), "no copy of the location survives, the GPS track's samples included");
        assert!(holds(&after, b"VIDEO-SAMPLE-BYTES"), "the picture is untouched");
        assert!(!holds(&after, &[0xE1, 0x23, 0x45, 0x67]), "creation and modification times are zeroed");

        // Still a valid file: the walk that refuses broken files accepts it,
        // and the video track's tables still point at the picture.
        let top = boxes(&after, 0..after.len(), true).expect("valid boxes");
        let moov = find(&top, b"moov").expect("moov");
        let kids = boxes(&after, moov.body..moov.end, false).expect("moov children");
        let kinds: Vec<[u8; 4]> = kids.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [*b"mvhd", *b"trak", *b"free", *b"free", *b"free"], "GPS track, udta and meta became padding");
        let trak = kids.get(1).unwrap();
        let mdia = find(&boxes(&after, trak.body..trak.end, false).unwrap(), b"mdia").unwrap();
        let mut ranges = Vec::new();
        let tables = sample_tables(&after, &boxes(&after, mdia.body..mdia.end, false).unwrap()).unwrap();
        tables.walk(after.len(), |r| {
            ranges.push(r);
            Ok(())
        })
        .unwrap();
        assert_eq!(&after[ranges[0].clone()], b"VIDEO-SAMPLE-BYTES");

        assert_eq!(strip_for_send("mp4", after.clone()).unwrap(), after, "stripping twice changes nothing");
    }

    #[test]
    fn a_webm_and_an_avi_lose_their_tags_and_keep_their_length() {
        let webm = webm_with_location();
        let out = strip_for_send("webm", webm.clone()).expect("webm strips");
        assert_eq!(out.len(), webm.len());
        assert!(!holds(&out, LOCATION) && !holds(&out, b"Holiday") && !holds(&out, &[1, 2, 3, 4, 5, 6, 7, 8]));
        assert!(holds(&out, b"FRAME"), "the cluster written without a size is walked, not voided");
        strip_matroska(&mut out.clone()).expect("the voided file still walks");

        let avi = avi_with_location();
        let out = strip_for_send("avi", avi.clone()).expect("avi strips");
        assert_eq!(out.len(), avi.len());
        assert!(!holds(&out, LOCATION) && !holds(&out, b"2026"));
        assert!(holds(&out, b"FRAME"));
    }

    #[test]
    fn a_jpeg_loses_its_gps_exif_and_keeps_its_orientation() {
        let before = jpeg_with_gps(6);
        assert!(holds(&before, LOCATION));
        let after = strip_for_send("jpg", before.clone()).expect("jpeg strips");

        assert!(!holds(&after, LOCATION), "Exif GPS, XMP, the comment and the trailing picture are gone");
        assert!(after.ends_with(&[0xFF, 0xD9]), "nothing follows the picture's end");
        let app1 = after.windows(8).position(|w| w == b"Exif\0\0MM").expect("orientation Exif kept") + 6;
        assert_eq!(exif_orientation(&after[app1..]), Some(6));
        let a = image::load_from_memory(&after).expect("still decodes").to_rgb8();
        let b = image::load_from_memory(&before).unwrap().to_rgb8();
        assert_eq!(a, b, "identical pixels");

        let upright = strip_for_send("jpg", jpeg_with_gps(1)).unwrap();
        assert!(!holds(&upright, b"Exif"), "an upright picture needs no Exif at all");
    }

    #[test]
    fn png_webp_and_heic_lose_their_gps() {
        let png = strip_for_send("png", png_with_gps()).expect("png strips");
        assert!(!holds(&png, LOCATION) && !holds(&png, b"eXIf"));
        image::load_from_memory(&png).expect("png still decodes");

        let webp = strip_for_send("webp", webp_with_gps(8)).expect("webp strips");
        assert!(!holds(&webp, LOCATION) && !holds(&webp, b"XMP "));
        assert_eq!(u32::from_le_bytes(webp[4..8].try_into().unwrap()) as usize, webp.len() - 8);
        let exif = webp.windows(4).position(|w| w == b"EXIF").expect("orientation kept") + 8;
        assert_eq!(exif_orientation(&webp[exif..]), Some(8));
        assert_eq!(webp[20] & 0x0C, 0x08, "VP8X now claims EXIF only");
        image::load_from_memory(&webp).expect("webp still decodes");

        let heic = heic_with_gps();
        let out = strip_for_send("heic", heic.clone()).expect("heic strips");
        assert_eq!(out.len(), heic.len());
        assert!(!holds(&out, LOCATION));
        assert!(holds(&out, b"HEVC-PICTURE"), "only the Exif item is zeroed");
    }

    /// Each read of a file the user is sending goes through the strip: the vault
    /// upload's FFI read has no harness of its own.
    #[test]
    fn every_send_read_goes_through_the_strip() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let body = |file: &str, from: &str| {
            let s = std::fs::read_to_string(src.join(file)).expect("read source").replace("\r\n", "\n");
            let start = s.find(from).unwrap_or_else(|| panic!("missing {from}"));
            let end = s[start..].find("\n}\n").expect("function end");
            s[start..start + end].to_string()
        };
        assert!(body("api/crdt.rs", "pub fn vault_upload_file(").contains("media_strip::read_for_send("), "the vault keeps the original photo");
        assert!(body("node/file_handler.rs", "pub(crate) async fn handle_send_file(").contains("media_strip::read_for_send("));
    }

    #[test]
    fn media_that_does_not_parse_is_refused_and_files_pass_untouched() {
        assert!(strip_for_send("mp4", b"not really h264".to_vec()).is_err());
        let mut cut = mp4_with_location();
        cut.truncate(cut.len() - 30);
        assert!(strip_for_send("mov", cut).is_err(), "a box past the end is refused");
        let no_movie = [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", LOCATION)].concat();
        assert!(strip_for_send("mp4", no_movie).is_err(), "boxes without a movie are not a video");
        assert!(strip_for_send("jpg", b"\xFF\xD8\xFF\xE1\xFF\xFF".to_vec()).is_err());
        assert!(strip_for_send("heic", b"plain text".to_vec()).is_err());

        let doc = b"%PDF-1.7 with a location +37.7749-122.4194".to_vec();
        assert_eq!(strip_for_send("pdf", doc.clone()).unwrap(), doc, "a file keeps its bytes");
        assert!(strips_on_send("MOV") && strips_on_send("heic") && !strips_on_send("pdf") && !strips_on_send("ogg"));
    }

    /// `f`'s answer, if it comes within `secs` on a thread of its own.
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let _ = tx.send(f());
            })
            .expect("spawn");
        rx.recv_timeout(std::time::Duration::from_secs(secs)).ok()
    }

    /// HOL-SEC-267: a GIF block the strip keeps that runs past the end of the
    /// file is refused; 0.14 panicked slicing it.
    #[test]
    fn a_kept_gif_block_past_the_end_is_refused() {
        for gif in gifs_with_a_kept_block_past_the_end() {
            assert!(strip_for_send("gif", gif).is_err());
        }
        let gif = gif_with_location();
        let out = strip_for_send("gif", gif.clone()).expect("a whole GIF strips");
        assert!(!holds(&out, LOCATION), "the comment and the XMP packet went");
        assert!(holds(&out, b"NETSCAPE2.0") && holds(&out, b"hi!"), "the loop count and the text stay");
        // A dropped block cut short refuses the file too: 0.14 sent the copy
        // made so far, a GIF cut short (HOL-SEC-283).
        let cut = [&gif[..gif.len() - 1], &[0x21, 0xFE, 200, 1, 2]].concat();
        assert!(strip_for_send("gif", cut).is_err());
    }

    /// HOL-SEC-268: AVI header lists nest at most 16 deep; 0.14 recursed into
    /// each one and a crafted file overflowed the stack.
    #[test]
    fn a_deeply_nested_avi_is_refused() {
        assert!(strip_for_send("avi", avi_nested(16)).is_ok(), "within the bound it strips");
        assert!(strip_for_send("avi", avi_nested(17)).is_err());
        let deep = avi_nested(200_000);
        let answer = within(20, move || strip_for_send("avi", deep).is_err());
        assert_eq!(answer, Some(true), "refused on a 1 MiB stack");
    }

    /// HOL-SEC-269: sample tables and item locations that cost 0.14 billions
    /// of steps take one pass, with 0.14's answer.
    #[test]
    fn crafted_tables_take_one_pass() {
        let mp4 = mp4_with_empty_chunk_runs(150_000, 150_000);
        let out = within(20, move || strip_for_send("mp4", mp4)).expect("runs of empty chunks take one pass");
        assert!(!holds(&out.expect("an empty GPS track strips"), b"trak"), "the track went");

        // Each names Exif items no entry places, refused since HOL-SEC-310
        // once the whole table is read.
        let heic = heic_with_empty_extents(50_000);
        let out = within(20, move || strip_for_send("heic", heic).is_ok());
        assert_eq!(out, Some(false), "extents with no fields take one pass");

        let heic = heic_with_many_exif_items(60_000, 4, 0xFFFF);
        let out = within(20, move || strip_for_send("heic", heic).is_ok());
        assert_eq!(out, Some(false), "each item is looked up once, not per extent");
        let heic = heic_with_many_exif_items(60_000, 300_000, 1);
        let out = within(20, move || strip_for_send("heic", heic).is_ok());
        assert_eq!(out, Some(false), "each item is looked up in a set");

        // An empty run naming a chunk past the offset table is refused, and so
        // is the Exif item written with no fields, as in 0.14.
        let mut bad = mp4_with_empty_chunk_runs(2, 4);
        let at = bad.windows(4).position(|w| w == b"stsc").unwrap() + 24;
        bad[at..at + 4].copy_from_slice(&6u32.to_be_bytes());
        assert!(strip_for_send("mp4", bad).is_err());
        let mut exif = heic_with_empty_extents(1);
        let at = exif.windows(4).position(|w| w == b"iloc").unwrap() + 12;
        exif[at..at + 2].copy_from_slice(&[0, 2]);
        assert!(strip_for_send("heic", exif).is_err());

        // Empty runs that name no chunk, an Exif item listing no extent, and
        // extents of index fields alone pass, as in 0.14.
        let mut fine = mp4_with_empty_chunk_runs(2, 4);
        let at = fine.windows(4).position(|w| w == b"stsc").unwrap() + 12;
        fine[at..at + 4].copy_from_slice(&9u32.to_be_bytes());
        fine[at + 12..at + 16].copy_from_slice(&7u32.to_be_bytes());
        assert!(strip_for_send("mp4", fine).is_ok());
        let mut none = heic_with_empty_extents(1);
        let at = none.windows(4).position(|w| w == b"iloc").unwrap() + 12;
        none[at..at + 6].copy_from_slice(&[0, 2, 0, 0, 0, 0]);
        assert!(strip_for_send("heic", none).is_ok());
        let infe = full(b"infe", 2, &[&[0, 2, 0, 0][..], b"Exif", b"\0"].concat());
        let items = [&[0, 5, 0, 0, 0, 0, 0, 2][..], &[0, 2, 0, 0, 0, 0, 0, 1], &[0, 2, 0, 0, 0, 0, 0, 0]].concat();
        let iloc = full(b"iloc", 1, &[&[0x00, 0x04, 0, 2][..], &items].concat());
        let meta = full(b"meta", 0, &[full(b"iinf", 0, &[&[0, 1][..], &infe].concat()), iloc].concat());
        assert!(strip_for_send("heic", [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), meta].concat()).is_ok());
    }

    /// HOL-SEC-301: a WebP's EXIF chunks cost what they hold; 0.14 walked up
    /// to 65535 IFD entries past the end of each one.
    #[test]
    fn a_webp_of_many_exif_chunks_takes_one_pass() {
        let webp = webp_with_many_exif_chunks(500_000);
        let out = within(20, move || strip_for_send("webp", webp).map(|o| o.len()));
        assert_eq!(out, Some(Ok(12)), "every EXIF chunk goes, in one pass");
        // An orientation past an IFD the count overstates is still found.
        let mut tiff = exif_with_gps(6);
        tiff[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert_eq!(exif_orientation(&tiff), Some(6));
        assert_eq!(exif_orientation(&tiff[..20]), Some(6), "an entry cut after its value still counts");
    }

    /// HOL-SEC-302: a fixed-size sample table names up to a sample per byte,
    /// and the strip holds none of them; 0.14 held about 24 bytes a sample.
    #[test]
    fn a_fixed_size_sample_table_is_walked_without_holding_it() {
        let mp4 = mp4_with_one_byte_samples(4 << 20);
        let len = mp4.len();
        let (out, peak) = within(20, move || crate::test_alloc::peak_during(|| strip_for_send("mp4", mp4))).expect("in time");
        let out = out.expect("a GPS track of one-byte samples strips");
        assert_eq!(out.len(), len);
        assert!(out.windows(4).all(|w| w != [7; 4]), "every sample was zeroed");
        assert!(peak < len / 4, "held {peak} bytes stripping a {len} byte file");
    }

    /// HOL-SEC-304: a GIF cut inside its header or colour table is refused;
    /// 0.14 passed it on unchanged, whatever it held.
    #[test]
    fn a_gif_cut_inside_its_header_is_refused() {
        let gif = gif_with_location();
        for cut in [6, 12, 13, 18] {
            assert!(strip_for_send("gif", gif[..cut].to_vec()).is_err(), "cut at {cut}");
        }
        let mut big_table = gif.clone();
        big_table[10] = 0x87;
        assert!(strip_for_send("gif", [&big_table[..], LOCATION].concat()).is_err(), "a colour table the file does not hold");
        assert_eq!(strip_for_send("gif", gif[..19].to_vec()).unwrap(), gif[..19], "a whole header and table strip");
    }

    /// HOL-SEC-269: the samples and extents to zero may cover the file twice
    /// over, never more.
    #[test]
    fn metadata_may_cover_the_file_at_most_twice() {
        assert!(strip_for_send("mp4", mp4_with_shared_chunk_offsets(2, 1 << 20)).is_ok());
        assert!(strip_for_send("mp4", mp4_with_shared_chunk_offsets(3, 1 << 20)).is_err());
        assert!(strip_for_send("heic", heic_with_overlapping_exif_extents(1, 2, 1 << 20, 1 << 20)).is_ok());
        assert!(strip_for_send("heic", heic_with_overlapping_exif_extents(1, 3, 1 << 20, 1 << 20)).is_err());
    }

    /// HOL-SEC-302: each sample table must fit its own box; one entry more is
    /// refused, whichever table it is.
    #[test]
    fn a_sample_table_longer_than_its_box_is_refused() {
        let at = |d: &[u8], kind: &[u8; 4]| d.windows(4).position(|w| w == kind).unwrap() + 4;
        let honest = mp4_with_one_byte_samples(16);
        assert!(strip_for_send("mp4", honest.clone()).is_ok());
        for (kind, count_at) in [(b"stsc", 4), (b"stco", 4)] {
            let mut d = honest.clone();
            let p = at(&d, kind) + count_at;
            let n = u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) + 1;
            d[p..p + 4].copy_from_slice(&n.to_be_bytes());
            assert!(strip_for_send("mp4", d).is_err(), "{}", String::from_utf8_lossy(kind));
        }
        // Variable sizes: one more than the box holds.
        let mut d = mp4_with_chunk_runs();
        let p = at(&d, b"stsz") + 8;
        d[p..p + 4].copy_from_slice(&4u32.to_be_bytes());
        assert!(strip_for_send("mov", d).is_err(), "stsz");
        let co64 = mp4_with_co64(16);
        assert!(strip_for_send("mp4", co64.clone()).is_ok());
        let mut d = co64;
        let p = at(&d, b"co64") + 4;
        d[p..p + 4].copy_from_slice(&2u32.to_be_bytes());
        assert!(strip_for_send("mp4", d).is_err(), "co64");
    }

    /// HOL-SEC-302: a sample table whose count reaches past its box to the end
    /// of the file is refused before any of it is read, whichever table it is.
    #[test]
    fn a_sample_table_reaching_past_its_box_holds_nothing() {
        for table in [b"stsz", b"stsc", b"stco", b"co64"] {
            let co = if table == b"co64" {
                full(b"co64", 0, &[&1u32.to_be_bytes()[..], &0u64.to_be_bytes()].concat())
            } else {
                full(b"stco", 0, &[1u32.to_be_bytes(), 0u32.to_be_bytes()].concat())
            };
            let stsz = full(b"stsz", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes()].concat());
            let stsc = full(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes()].concat());
            let mut d = [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &meta_trak([stsz, stsc, co].concat())), bx(b"free", &vec![0x33u8; 4 << 20])].concat();
            let body = body_of(&d, table, 0);
            let (count_at, first, width) = match table {
                b"stsz" => (8, 12, 4),
                b"stsc" => (4, 8, 12),
                b"stco" => (4, 8, 4),
                _ => (4, 8, 8),
            };
            if table == b"stsz" {
                d[body + 4..body + 8].copy_from_slice(&0u32.to_be_bytes());
            }
            let n = ((d.len() - (body + first)) / width) as u32;
            d[body + count_at..body + count_at + 4].copy_from_slice(&n.to_be_bytes());
            let len = d.len() as i64;
            let (refused, peak) = peak_of(move || strip_for_send("mp4", d).is_err());
            let name = String::from_utf8_lossy(table);
            assert!(refused, "{name}");
            assert!(peak < len / 8, "{name}: held {peak} bytes stripping a {len} byte file");
        }
    }

    /// HOL-SEC-303: a box list takes exactly the room its boxes need, so a
    /// count just past a power of two does not double it.
    #[test]
    fn a_box_list_takes_the_room_it_holds() {
        let mp4 = mp4_of_empty_boxes((512 << 10) + 1);
        let len = mp4.len() as i64;
        let (_, peak) = peak_of(move || strip_for_send("mp4", mp4).is_ok());
        assert!(peak < 2 * len, "held {peak} bytes stripping a {len} byte file");
    }

    /// A box written with a 64-bit size keeps its whole header when freed.
    #[test]
    fn a_box_with_a_64_bit_size_keeps_its_header() {
        let mut udta = vec![0, 0, 0, 1];
        udta.extend_from_slice(b"udta");
        udta.extend_from_slice(&(16 + LOCATION.len() as u64).to_be_bytes());
        udta.extend_from_slice(LOCATION);
        let out = strip_for_send("mp4", [mp4_with_location(), udta.clone()].concat()).unwrap();
        let tail = &out[out.len() - udta.len()..];
        assert_eq!(tail[..16], [&[0, 0, 0, 1][..], b"free", &udta[8..16]].concat());
        assert!(tail[16..].iter().all(|b| *b == 0));
    }

    /// `mp4_with_one_byte_samples` with 64-bit chunk offsets.
    fn mp4_with_co64(samples: u32) -> Vec<u8> {
        let mp4 = mp4_with_one_byte_samples(samples);
        let p = mp4.windows(4).position(|w| w == b"stco").unwrap() - 4;
        let at = u32::from_be_bytes(mp4[p + 16..p + 20].try_into().unwrap());
        let co64 = full(b"co64", 0, &[&1u32.to_be_bytes()[..], &(u64::from(at)).to_be_bytes()].concat());
        // The box grows by 4 bytes: every enclosing size grows with it.
        let mut out = [&mp4[..p], &co64[..], &mp4[p + 20..]].concat();
        for kind in [b"moov", b"trak", b"mdia", b"minf", b"stbl"] {
            let q = out.windows(4).position(|w| w == kind).unwrap() - 4;
            let n = u32::from_be_bytes(out[q..q + 4].try_into().unwrap()) + 4;
            out[q..q + 4].copy_from_slice(&n.to_be_bytes());
        }
        out
    }

    // Review round (fix-media-strip): HOL-SEC-269, 302, 303.

    fn meta_trak(stbl: Vec<u8>) -> Vec<u8> {
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat());
        bx(b"trak", &bx(b"mdia", &[hdlr, bx(b"minf", &bx(b"stbl", &stbl))].concat()))
    }

    /// A timed metadata track whose `chunks` chunks all start at the same offset,
    /// each one sample of `sample` bytes: every sample zeroes the same bytes.
    fn mp4_with_shared_chunk_offsets(chunks: u32, sample: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0");
        let at = ftyp.len() as u32 + 8;
        let stsz = full(b"stsz", 0, &[sample.to_be_bytes(), chunks.to_be_bytes()].concat());
        let stsc = full(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes()].concat());
        let stco = full(b"stco", 0, &[&chunks.to_be_bytes()[..], &at.to_be_bytes().repeat(chunks as usize)].concat());
        [ftyp, bx(b"mdat", &vec![7u8; sample as usize]), bx(b"moov", &meta_trak([stsz, stsc, stco].concat()))].concat()
    }

    /// A HEIC whose one Exif item is listed `items` times, each with `extents`
    /// extents of `len` bytes from offset 0 (no offset field), then `pad` bytes.
    fn heic_with_overlapping_exif_extents(items: u16, extents: u16, len: u32, pad: usize) -> Vec<u8> {
        let infe = full(b"infe", 2, &[&[0, 2, 0, 0][..], b"Exif", b"\0"].concat());
        let iinf = full(b"iinf", 0, &[&[0, 1][..], &infe].concat());
        let mut iloc = vec![0x04, 0x00];
        iloc.extend_from_slice(&items.to_be_bytes());
        for _ in 0..items {
            iloc.extend_from_slice(&[0, 2, 0, 0]);
            iloc.extend_from_slice(&extents.to_be_bytes());
            iloc.extend_from_slice(&len.to_be_bytes().repeat(extents as usize));
        }
        let meta = full(b"meta", 0, &[iinf, full(b"iloc", 0, &iloc)].concat());
        [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), meta, bx(b"mdat", &vec![1u8; pad])].concat()
    }

    fn body_of(d: &[u8], kind: &[u8; 4], nth: usize) -> usize {
        let mut seen = 0;
        for p in 0..d.len() - 4 {
            if &d[p..p + 4] == kind {
                if seen == nth {
                    return p + 4;
                }
                seen += 1;
            }
        }
        panic!("no {:?}", kind);
    }

    /// One timed metadata track whose variable sizes, chunk runs and chunk
    /// offsets each claim every entry up to the end of the file, so the three
    /// tables are read over the same `tail` bytes, far past their own boxes.
    fn mp4_with_tables_past_their_boxes(tail: usize) -> Vec<u8> {
        let stsz = full(b"stsz", 0, &[0u32.to_be_bytes(), 0u32.to_be_bytes()].concat());
        let stsc = full(b"stsc", 0, &0u32.to_be_bytes());
        let stco = full(b"stco", 0, &0u32.to_be_bytes());
        let mut d = [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &meta_trak([stsz, stsc, stco].concat())), bx(b"free", &vec![0x11u8; tail])].concat();
        let len = d.len();
        let (sz, sc, co) = (body_of(&d, b"stsz", 0), body_of(&d, b"stsc", 0), body_of(&d, b"stco", 0));
        d[sz + 8..sz + 12].copy_from_slice(&(((len - (sz + 12)) / 4) as u32).to_be_bytes());
        d[sc + 4..sc + 8].copy_from_slice(&(((len - (sc + 8)) / 12) as u32).to_be_bytes());
        d[co + 4..co + 8].copy_from_slice(&(((len - (co + 8)) / 4) as u32).to_be_bytes());
        d
    }

    /// `tracks` timed metadata tracks, each with one sample and a chunk offset
    /// table whose count reaches the end of the file: each track re-reads the
    /// same `tail` bytes.
    fn mp4_with_many_tracks_reading_one_tail(tracks: usize, tail: usize) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0");
        let mdat = bx(b"mdat", &[5u8; 64]);
        let at = (ftyp.len() + 8) as u32;
        let trak = || {
            let stsz = full(b"stsz", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes()].concat());
            let stsc = full(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes()].concat());
            let stco = full(b"stco", 0, &[0u32.to_be_bytes(), at.to_be_bytes()].concat());
            meta_trak([stsz, stsc, stco].concat())
        };
        let traks: Vec<u8> = (0..tracks).flat_map(|_| trak()).collect();
        let mut d = [ftyp, mdat, bx(b"moov", &traks), bx(b"free", &vec![0x22u8; tail])].concat();
        let len = d.len();
        let bodies: Vec<usize> = d.windows(4).enumerate().filter(|(_, w)| *w == b"stco").map(|(p, _)| p + 4).collect();
        assert_eq!(bodies.len(), tracks);
        for co in bodies {
            d[co + 4..co + 8].copy_from_slice(&(((len - (co + 8)) / 4) as u32).to_be_bytes());
        }
        d
    }

    /// A moov holding nothing but `n` empty 8-byte boxes.
    fn mp4_of_empty_boxes(n: usize) -> Vec<u8> {
        let kids: Vec<u8> = (0..n).flat_map(|_| bx(b"free", &[])).collect();
        [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &kids)].concat()
    }

    fn peak_of<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> (T, i64) {
        let (out, peak) = within(600, move || crate::test_alloc::peak_during(f)).expect("finished");
        (out, peak as i64)
    }

    // ── failing tests ──────────────────────────────────────────────────────────

    #[test]
    fn rev_a_metadata_track_whose_chunks_share_an_offset_takes_one_pass() {
        // 8 MiB file: 2^20 chunks, each one 4 MiB sample over the same bytes.
        let mp4 = mp4_with_shared_chunk_offsets(1 << 20, 4 << 20);
        let out = within(20, move || strip_for_send("mp4", mp4).is_ok());
        assert!(out.is_some(), "every sample zeroes the same 4 MiB: the strip is still running after 20 s");
    }

    #[test]
    fn rev_a_heic_whose_exif_extents_overlap_takes_one_pass() {
        // ~8 MiB file: 2^20 extents of the Exif item, each the first 4 MiB.
        let heic = heic_with_overlapping_exif_extents(16, 0xFFFF, 4 << 20, 4 << 20);
        let out = within(20, move || strip_for_send("heic", heic).is_ok());
        assert!(out.is_some(), "every extent zeroes the same 4 MiB: the strip is still running after 20 s");
    }

    #[test]
    fn rev_many_metadata_tracks_cost_what_the_file_holds() {
        // ~6 MiB file: 20,000 tracks, each reading the same 3 MiB tail as offsets.
        let mp4 = mp4_with_many_tracks_reading_one_tail(20_000, 3 << 20);
        let out = within(20, move || strip_for_send("mp4", mp4).is_ok());
        assert!(out.is_some(), "each track re-reads the tail past its own box: still running after 20 s");
    }

    #[test]
    fn rev_sample_tables_hold_at_most_twice_the_file() {
        let mp4 = mp4_with_tables_past_their_boxes(4 << 20);
        let len = mp4.len() as i64;
        let (_, peak) = peak_of(move || strip_for_send("mp4", mp4).is_ok());
        assert!(peak < 2 * len, "held {peak} bytes ({}x) stripping a {len} byte file", peak as f64 / len as f64);
    }

    #[test]
    fn rev_a_box_list_holds_at_most_twice_the_file() {
        let mp4 = mp4_of_empty_boxes(512 << 10);
        let len = mp4.len() as i64;
        let (_, peak) = peak_of(move || strip_for_send("mp4", mp4).is_ok());
        assert!(peak < 2 * len, "held {peak} bytes ({}x) stripping a {len} byte file", peak as f64 / len as f64);
    }

    #[test]
    fn rev_a_heic_extent_list_holds_at_most_twice_the_file() {
        // 2^20 one-byte extents of the Exif item, disjoint enough to finish.
        let heic = heic_with_overlapping_exif_extents(16, 0xFFFF, 1, 16);
        let len = heic.len() as i64;
        let (_, peak) = peak_of(move || strip_for_send("heic", heic).is_ok());
        assert!(peak < 2 * len, "held {peak} bytes ({}x) stripping a {len} byte file", peak as f64 / len as f64);
    }

    /// A fragmented mp4: a video track and a GPS track, one sample each in the
    /// `mdat` after one `moof`. `mode` picks how the GPS fragment names its
    /// data: 0 its `moof` as base plus a data offset, 1 an explicit base offset
    /// (the `moof` start, written out) plus a data offset,
    /// 2 no base at all (after the video fragment's data), 3 a sample size from
    /// `trex`, 4 no sample size anywhere. Returns the file and the GPS sample.
    fn fragmented_mp4_with_gps(mode: u8) -> (Vec<u8>, Range<usize>) {
        let video = b"VIDEO-FRAGMENT".to_vec();
        let gps = [b"GPS ".as_slice(), LOCATION].concat();
        let (vlen, glen) = (video.len() as u32, gps.len() as u32);
        let flagged = |kind: &[u8; 4], flags: u32, body: &[u8]| bx(kind, &[&flags.to_be_bytes()[..], body].concat());
        let tkhd = |id: u8| full(b"tkhd", 0, &[&[0u8; 8][..], &[0, 0, 0, id], &[0; 68]].concat());
        let hdlr = |h: &[u8; 4]| full(b"hdlr", 0, &[&[0u8; 4][..], h, &[0; 12]].concat());
        let trak = |id: u8, h: &[u8; 4]| bx(b"trak", &[tkhd(id), bx(b"mdia", &hdlr(h))].concat());
        let trex = |id: u8, size: u32| full(b"trex", 0, &[&[0, 0, 0, id][..], &[0, 0, 0, 1], &[0; 4], &size.to_be_bytes(), &[0; 4]].concat());
        let mut mvex = trex(1, 0);
        if mode != 4 {
            mvex.extend(trex(2, if mode == 3 { glen } else { 0 }));
        }
        let ftyp = bx(b"ftyp", b"iso5\0\0\0\0iso5");
        let moov = bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), trak(1, b"vide"), trak(2, b"meta"), bx(b"mvex", &mvex)].concat());
        let at = (ftyp.len() + moov.len()) as u32;
        let moof = |data: u32| {
            // The video run's records hold a duration and a size.
            let vbase = if mode == 2 { 0 } else { 0x02_0000 };
            let vtraf = [flagged(b"tfhd", vbase, &[0, 0, 0, 1]), flagged(b"trun", 0x301, &[&1u32.to_be_bytes()[..], &data.to_be_bytes(), &[0, 0, 0, 1], &vlen.to_be_bytes()].concat())].concat();
            let gtraf = match mode {
                0 => [flagged(b"tfhd", 0x02_0010, &[&[0, 0, 0, 2][..], &glen.to_be_bytes()].concat()), flagged(b"trun", 0x001, &[&1u32.to_be_bytes()[..], &(data + vlen).to_be_bytes()].concat())].concat(),
                1 => [flagged(b"tfhd", 0x11, &[&[0, 0, 0, 2][..], &u64::from(at).to_be_bytes(), &glen.to_be_bytes()].concat()), flagged(b"trun", 0x001, &[&1u32.to_be_bytes()[..], &(data + vlen).to_be_bytes()].concat())].concat(),
                2 => [flagged(b"tfhd", 0x10, &[&[0, 0, 0, 2][..], &glen.to_be_bytes()].concat()), flagged(b"trun", 0, &1u32.to_be_bytes())].concat(),
                _ => [flagged(b"tfhd", 0x02_0000, &[0, 0, 0, 2]), flagged(b"trun", 0x001, &[&1u32.to_be_bytes()[..], &(data + vlen).to_be_bytes()].concat())].concat(),
            };
            bx(b"moof", &[full(b"mfhd", 0, &[0, 0, 0, 1]), bx(b"traf", &vtraf), bx(b"traf", &gtraf)].concat())
        };
        let data = moof(0).len() as u32 + 8;
        let file = [ftyp, moov, moof(data), bx(b"mdat", &[video, gps.clone()].concat())].concat();
        let (n, g) = (file.len(), file.len() - gps.len());
        (file, g..n)
    }

    /// HOL-SEC-305: a fragmented movie's GPS samples are zeroed in its `moof`
    /// runs however the fragment names their place, and nothing else changes.
    #[test]
    fn a_fragmented_movie_loses_its_gps_samples() {
        for mode in 0..4 {
            let (mp4, gps) = fragmented_mp4_with_gps(mode);
            let mut want = mp4.clone();
            want[gps].fill(0);
            assert_eq!(strip_for_send("mp4", mp4).unwrap(), want, "mode {mode}");
        }
        // A GPS run whose size nothing gives is refused.
        assert!(strip_for_send("mp4", fragmented_mp4_with_gps(4).0).is_err());
        // So is a run longer than its box, in any track of such a movie.
        let (mut mp4, _) = fragmented_mp4_with_gps(0);
        let t = mp4.windows(4).position(|w| w == b"trun").unwrap() + 4;
        mp4[t + 4..t + 8].copy_from_slice(&2u32.to_be_bytes());
        assert!(strip_for_send("mp4", mp4).is_err());
        // Without a timed-metadata track every byte stays, as in 0.14.
        let (mut plain, _) = fragmented_mp4_with_gps(0);
        let h = plain.windows(4).position(|w| w == b"meta").unwrap();
        plain[h..h + 4].copy_from_slice(b"vide");
        assert_eq!(strip_for_send("mp4", plain.clone()).unwrap(), plain);
    }

    /// A HEIC that also holds a movie whose user data names a place.
    fn heic_with_a_movie() -> (Vec<u8>, Vec<u8>) {
        let xyz = bx(b"\xA9xyz", &[&[0, LOCATION.len() as u8 + 1, 0x15, 0xC7][..], LOCATION, b"/"].concat());
        let moov = bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), bx(b"udta", &xyz)].concat());
        ([heic_with_gps(), moov.clone()].concat(), moov)
    }

    /// HOL-SEC-307: a HEIF that also holds a movie has the movie walked as a
    /// video's is; its items are stripped as before.
    #[test]
    fn a_heif_with_a_movie_loses_the_movies_location() {
        let (heic, moov) = heic_with_a_movie();
        let mut freed = moov;
        let u = freed.windows(4).position(|w| w == b"udta").unwrap();
        freed[u..u + 4].copy_from_slice(b"free");
        freed[u + 4..].fill(0);
        let want = [strip_for_send("heic", heic_with_gps()).unwrap(), freed].concat();
        assert_eq!(strip_for_send("heic", heic).unwrap(), want);
    }

    /// A fragmented movie or a HEIF with a movie, received and sent on, leaves
    /// without its location.
    #[test]
    fn a_forwarded_fragment_or_sequence_loses_its_location() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let mut camm = mp4_with_location();
        let h = nth(&camm, b"hdlr", 1) + 12;
        camm[h..h + 4].copy_from_slice(b"camm");
        for (name, bytes) in [("frag.mp4", fragmented_mp4_with_gps(2).0), ("seq.heic", heic_with_a_movie().0), ("camm.mp4", camm)] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            assert!(!holds(&read_for_send(&path).expect(name), LOCATION), "{name}");
        }
    }

    /// Where `kind` occurs the `n`th time (from 0).
    fn nth(d: &[u8], kind: &[u8], n: usize) -> usize {
        d.windows(kind.len()).enumerate().filter(|(_, w)| *w == kind).nth(n).expect("present").0
    }

    /// HOL-SEC-306: the other places a location is kept lose it, and only
    /// those bytes change: a `camm` track goes like a `meta` one, a `gps ` box
    /// in `moov` or at the top becomes padding, and Matroska Attachments and
    /// Chapters become Void (ported from the 0.16 walker's test).
    #[test]
    fn other_location_carriers_lose_the_location() {
        let freed = |b: &[u8]| [&b[..4], b"free", &vec![0; b.len() - 8]].concat();
        // Google's camera motion track (`camm` handler) carries GPS packets.
        let mut camm = mp4_with_location();
        let h = nth(&camm, b"hdlr", 1) + 12;
        assert_eq!(&camm[h..h + 4], b"meta");
        camm[h..h + 4].copy_from_slice(b"camm");
        assert_eq!(strip_for_send("mp4", camm).unwrap(), strip_for_send("mp4", mp4_with_location()).unwrap(), "camm track");
        // A Novatek dashcam's `gps ` box in `moov`, and one at the top level.
        let gps = bx(b"gps ", LOCATION);
        let mvhd = full(b"mvhd", 0, &[0u8; 96]);
        let in_moov = |g: &[u8]| [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &[&mvhd[..], g].concat())].concat();
        assert_eq!(strip_for_send("mp4", in_moov(&gps)).unwrap(), in_moov(&freed(&gps)), "gps box in moov");
        let top = [mp4_with_location(), gps.clone()].concat();
        let want = [strip_for_send("mp4", mp4_with_location()).unwrap(), freed(&gps)].concat();
        assert_eq!(strip_for_send("mp4", top).unwrap(), want, "top-level gps box");
        let heic = [heic_with_gps(), gps.clone()].concat();
        let want = [strip_for_send("heic", heic_with_gps()).unwrap(), freed(&gps)].concat();
        assert_eq!(strip_for_send("heic", heic).unwrap(), want, "gps box beside a HEIF's items");
        // A Matroska attached file that is not a font (here one with no type
        // or name at all) becomes Void; Chapters stay as they are.
        let mut webm = webm_with_location();
        webm.truncate(nth(&webm, &[0x12, 0x54, 0xC3, 0x67], 0));
        let file = ebml(&[0x61, 0xA7], &ebml(&[0x46, 0x5C], LOCATION));
        let el = ebml(&[0x19, 0x41, 0xA4, 0x69], &file);
        let mut voided = el.clone();
        let n = voided.len();
        void(&mut voided, n - file.len(), n);
        let want = [strip_for_send("mkv", webm.clone()).unwrap(), voided].concat();
        assert_eq!(strip_for_send("mkv", [webm.clone(), el].concat()).unwrap(), want, "attachments");
        let chapters = ebml(&[0x10, 0x43, 0xA7, 0x70], &ebml(&[0x45, 0xB9], &ebml(&[0xB6], &ebml(&[0x80], &ebml(&[0x85], b"Opening")))));
        let want = [strip_for_send("mkv", webm.clone()).unwrap(), chapters.clone()].concat();
        assert_eq!(strip_for_send("mkv", [webm, chapters].concat()).unwrap(), want, "chapters");
    }

    /// A file received from someone and sent on is read through the same
    /// strip, so each crafted file above is refused or cleaned in time.
    #[test]
    fn a_forwarded_crafted_file_is_refused_or_cleaned_in_time() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let [gif, _] = gifs_with_a_kept_block_past_the_end();
        let cases = [
            ("got.gif", gif, false),
            ("got.avi", avi_nested(200_000), false),
            ("got.mp4", mp4_with_empty_chunk_runs(150_000, 150_000), true),
            ("got.heic", heic_with_empty_extents(50_000), false),
            ("got.webp", webp_with_many_exif_chunks(500_000), true),
            ("cut.gif", gif_with_location()[..13].to_vec(), false),
            ("shared.mp4", mp4_with_shared_chunk_offsets(1 << 16, 1 << 20), false),
            ("overlap.heic", heic_with_overlapping_exif_extents(1, 4096, 1 << 20, 1 << 20), false),
        ];
        for (name, bytes, sends) in cases {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            let answer = within(20, move || read_for_send(&path).map(|_| ()));
            assert_eq!(answer, Some(if sends { Ok(()) } else { Err(REFUSED.to_string()) }), "{name}");
        }
    }

    /// Every honest file strips to the bytes 0.14 gave, and every damaged copy
    /// gets 0.14's answer, a 0.14 panic counting as a refusal, except where a
    /// rule added since refuses it: a GIF cut inside its header or colour table
    /// (HOL-SEC-304), a sample table longer than its box (HOL-SEC-302), and a
    /// HEIF still holding the start of an Exif block or XMP packet outside its
    /// item list (HOL-SEC-310: 192 damaged HEIC copies whose Exif the damage hid
    /// from the clean, every other answer byte for byte as before). Telling
    /// files by their bytes (HOL-SEC-283) changes only damaged GIF and JPEG
    /// copies: a GIF cut inside a block or holding a byte that starts none is
    /// refused where 0.14 sent what it had copied, and a JPEG whose damaged
    /// trailing picture still holds Exif is refused where 0.14 dropped it.
    /// HOL-SEC-287 changed 32 answers, all in the honest JPEGs' Exif-only
    /// trailing picture: cut inside its Exif block's header it is refused (it
    /// left raw), with its EOI cut or damaged it leaves cleaned to the cut (it
    /// was refused for the raw Exif), and nothing past a later picture's walk
    /// leaves. The JPEG allowlist
    /// (HOL-SEC-289) changes only damaged JPEG copies: a damaged Exif or comment
    /// marker (18 copies 0.14 sent with the place) or a damaged marker or field
    /// in a kept block refuses, a damaged JFIF signature drops its APP0, and
    /// the Exif-only trailing picture with a damaged Exif or end marker is
    /// refused where HOL-SEC-287 sent the pictures before it; nothing 0.14
    /// refused is sent. The first
    /// two rules' digest was taken on 0.14.3's base 4232da60. A Matroska file
    /// is not damaged byte by byte here: a changed media type turns a kept font
    /// into a voided file (HOL-SEC-306).
    #[test]
    fn strip_answers_as_0_14_did() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/image_check_fixtures");
        let honest: Vec<(&str, Vec<u8>)> = vec![
            ("mp4", mp4_with_location()),
            ("mov", mp4_with_chunk_runs()),
            ("webm", webm_with_location()),
            ("avi", avi_with_location()),
            ("avi", avi_nested(3)),
            ("jpg", jpeg_with_gps(1)),
            ("jpg", jpeg_with_gps(6)),
            ("png", png_with_gps()),
            ("webp", webp_with_gps(1)),
            ("webp", webp_with_gps(8)),
            ("heic", heic_with_gps()),
            ("heic", heic_with_split_exif()),
            ("gif", gif_with_location()),
            // Containers 0.14 never walked further, with nothing of the kind
            // HOL-SEC-305/306 remove: ffmpeg's fragmented layout (real, and as
            // the review built it) and a Matroska file with a font and chapters.
            ("mp4", fixture("frag_keyframe.mp4")),
            ("mp4", super::rev3::layout_for_test(b"vide", 0x02_0010)),
            ("mkv", fixture("fonts_chapters.mkv")),
        ];
        // A HEIF whose movie 0.14 sent whole loses only what a video's walk
        // takes (HOL-SEC-307); its items strip to the bytes 0.14 gave.
        let (heic, moov) = heic_with_a_movie();
        let moved = strip_for_send("heic", heic).unwrap();
        assert_eq!(moved[..moved.len() - moov.len()], strip_for_send("heic", heic_with_gps()).unwrap());
        let crafted: Vec<Vec<u8>> = (1..=8)
            .map(|k| std::fs::read(fixtures.join(format!("webp_panic_{k}.webp"))).expect("fixture"))
            .collect();
        let mut h = <sha2::Sha256 as sha2::Digest>::new();
        let mut answer = |ext: &str, data: &[u8]| {
            let out = std::panic::catch_unwind(|| strip_for_send(ext, data.to_vec()));
            let ok = matches!(out, Ok(Ok(_)));
            match out {
                Ok(Ok(b)) => {
                    sha2::Digest::update(&mut h, (b.len() as u64).to_le_bytes());
                    sha2::Digest::update(&mut h, &b);
                }
                _ => sha2::Digest::update(&mut h, b"refused"),
            }
            ok
        };
        for (ext, data) in &honest {
            assert!(answer(ext, data), "an honest {ext} strips");
        }
        for data in &crafted {
            answer("webp", data);
        }
        for (ext, data) in honest.iter().filter(|(ext, _)| ["mov", "mp4", "avi", "heic", "gif", "webm", "jpg", "webp"].contains(ext)) {
            for k in 0..data.len() {
                answer(ext, &data[..k]);
                for v in [0x00, 0x01, 0x7F, 0xFF, data[k] ^ 0x80] {
                    if v != data[k] {
                        let mut d = data.clone();
                        d[k] = v;
                        answer(ext, &d);
                    }
                }
            }
        }
        assert_eq!(hex::encode(sha2::Digest::finalize(h)), "23cc4d069a157f44966f59a107dbd9462e49020171d5f181e65cebdc429b65e7");
    }

    /// A GPS track whose chunks hold two, none, one and no samples.
    fn mp4_with_chunk_runs() -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"qt  \0\0\x02\0qt  ");
        let samples: [&[u8]; 3] = [b"GPS1+37", b"GPS2.7749", b"GPS3-122.4194"];
        let at = ftyp.len() as u32 + 8;
        let mdat = bx(b"mdat", &samples.concat());
        let len = |k: usize| samples[k].len() as u32;
        let run = |first: u32, n: u32| [first.to_be_bytes(), n.to_be_bytes(), 1u32.to_be_bytes()].concat();
        let stsc = full(b"stsc", 0, &[&4u32.to_be_bytes()[..], &run(1, 2), &run(2, 0), &run(3, 1), &run(4, 0)].concat());
        let sizes = [3u32, len(0), len(1), len(2)].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>();
        let stsz = full(b"stsz", 0, &[&[0u8; 4][..], &sizes].concat());
        let offsets = [4, at, at, at + len(0) + len(1), at].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>();
        let stco = full(b"stco", 0, &offsets);
        let stbl = bx(b"stbl", &[full(b"stsd", 0, &[0, 0, 0, 0]), stsc, stsz, stco].concat());
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat());
        let trak = bx(b"trak", &bx(b"mdia", &[hdlr, bx(b"minf", &stbl)].concat()));
        let moov = bx(b"moov", &[full(b"mvhd", 0, &[0x11; 96]), trak].concat());
        [ftyp, mdat, moov].concat()
    }

    /// A HEIC whose Exif item sits in two extents past a base offset, located
    /// by a version 1 `iloc`.
    fn heic_with_split_exif() -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        let exif = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif_with_gps(6)].concat();
        let half = exif.len() / 2;
        let meta = |base: u32| {
            let infe = |id: u8, t: &[u8; 4]| full(b"infe", 2, &[&[0, id, 0, 0][..], t, b"\0"].concat());
            let iinf = full(b"iinf", 0, &[&[0, 2][..], &infe(1, b"hvc1"), &infe(2, b"Exif")].concat());
            let ext = |off: usize, len: usize| [(off as u32).to_be_bytes(), (len as u32).to_be_bytes()].concat();
            let item1 = [&[0, 1, 0, 0, 0, 0][..], &base.to_be_bytes(), &[0, 1], &ext(0, 4)].concat();
            let item2 = [&[0, 2, 0, 0, 0, 0][..], &base.to_be_bytes(), &[0, 2], &ext(4, half), &ext(4 + half, exif.len() - half)].concat();
            full(b"meta", 0, &[iinf, full(b"iloc", 1, &[&[0x44, 0x40, 0, 2][..], &item1, &item2].concat())].concat())
        };
        let head = ftyp.len() + meta(0).len() + 8;
        let mdat = bx(b"mdat", &[b"HEVC".as_slice(), &exif].concat());
        [ftyp, meta(head as u32), mdat].concat()
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/image_check_fixtures").join(name)).expect("fixture")
    }

    /// Where the box `kind` sits in a file, `nth` from 0: its start and end.
    fn box_at(d: &[u8], kind: &[u8; 4], nth: usize) -> Range<usize> {
        let at = d.windows(4).enumerate().filter(|(_, w)| *w == kind).nth(nth).expect("box").0 - 4;
        at..at + u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize
    }

    /// HOL-SEC-305: ffmpeg's `-movflags frag_keyframe` (no `empty_moov`)
    /// lists the first fragment's samples in `moov`; a real file of that kind,
    /// with a GoPro-style GPS data track (handler `meta`), leaves without them.
    /// Nothing else of the media changes.
    #[test]
    fn rev3_a_real_frag_keyframe_movie_loses_its_gps_data_track() {
        let mov = fixture("frag_keyframe_gps.mov");
        let gps = mov.windows(LOCATION.len()).position(|w| w == LOCATION).expect("gps sample") - 4..;
        let gps = gps.start..gps.start + 44;
        let out = strip_for_send("mov", mov.clone()).expect("strips");
        assert_eq!(out.len(), mov.len());
        assert!(!holds(&out, LOCATION) && !holds(&out, b"+48.8584"), "the GPS sample left with the file");
        assert!(out[gps.clone()].iter().all(|b| *b == 0));
        let mdat = box_at(&mov, b"mdat", 0);
        assert_eq!(out[mdat.start..gps.start], mov[mdat.start..gps.start], "the first fragment's video stays");
        let moof = box_at(&mov, b"moof", 0).start;
        assert_eq!(out[moof..], mov[moof..], "the later fragments stay");
        assert!(holds(&out[box_at(&out, b"moov", 0)], b"meta"), "the GPS track stays, its fragments name it");
    }

    /// The ffmpeg layout of the review's test with the second track's `trex`
    /// cut to 16 body bytes (the 8 it lost become a `free` box).
    fn frag_layout_with_a_short_trex(handler: &[u8; 4], tfhd_flags: u32) -> Vec<u8> {
        let mut f = super::rev3::layout_for_test(handler, tfhd_flags);
        let t = box_at(&f, b"trex", 1);
        f[t.start..t.start + 4].copy_from_slice(&24u32.to_be_bytes());
        f[t.start + 24..t.end].copy_from_slice(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
        f
    }

    /// Info 1 of the final review: a fragmented movie without a timed-metadata
    /// track reads nothing 0.14 did not, so a `trex` shorter than the standard's
    /// is no reason to refuse it; with one, only a run that needs the missing
    /// default is refused.
    #[test]
    fn rev3_a_short_trex_refuses_only_where_a_gps_track_needs_it() {
        let plain = frag_layout_with_a_short_trex(b"vide", 0x02_0010);
        assert_eq!(strip_for_send("mp4", plain.clone()).unwrap(), plain, "no carrier: every byte as in 0.14");
        let mut mvex_broken = super::rev3::layout_for_test(b"vide", 0x02_0010);
        let t = box_at(&mvex_broken, b"trex", 1);
        mvex_broken[t.start..t.start + 4].copy_from_slice(&40u32.to_be_bytes());
        assert_eq!(strip_for_send("mp4", mvex_broken.clone()).unwrap(), mvex_broken, "no carrier: mvex is not read");
        // The GPS fragment names its own sample size, so the short trex is not needed.
        let out = strip_for_send("mp4", frag_layout_with_a_short_trex(b"meta", 0x02_0010)).expect("strips");
        assert!(!holds(&out, LOCATION) && !holds(&out, b"+48.8584"));
        // Here the size can come only from the trex the file cut short.
        assert!(strip_for_send("mp4", frag_layout_with_a_short_trex(b"meta", 0x02_0000)).is_err());
        assert!(strip_for_send("mp4", super::rev3::layout_for_test(b"meta", 0x02_0000)).is_ok(), "the whole trex gives it");
        // An mvex that does not parse gives no defaults, and refuses nothing
        // that needs none.
        let mut mvex_broken = super::rev3::layout_for_test(b"meta", 0x02_0010);
        let t = box_at(&mvex_broken, b"trex", 1);
        mvex_broken[t.start..t.start + 4].copy_from_slice(&40u32.to_be_bytes());
        let out = strip_for_send("mp4", mvex_broken).expect("strips");
        assert!(!holds(&out, b"+48.8584"));
    }

    /// Two tracks giving one id: that id's `moof` runs count as timed metadata
    /// if either track is, whichever comes first.
    #[test]
    fn rev3_two_tracks_with_one_id_count_as_timed_metadata() {
        for first_is_gps in [false, true] {
            let mut f = super::rev3::layout_for_test(b"meta", 0x02_0010);
            let t = box_at(&f, b"tkhd", 0).start + 20;
            f[t..t + 4].copy_from_slice(&2u32.to_be_bytes());
            if first_is_gps {
                let (a, b) = (box_at(&f, b"hdlr", 0).start + 16, box_at(&f, b"hdlr", 1).start + 16);
                f[a..a + 4].copy_from_slice(b"meta");
                f[b..b + 4].copy_from_slice(b"vide");
            }
            let out = strip_for_send("mp4", f).expect("strips");
            assert!(!holds(&out, b"+48.8584"), "first_is_gps {first_is_gps}");
        }
    }

    /// A fragmented movie's GPS track whose `tkhd` holds no id is refused: its
    /// runs could not be told from another track's. A video track without one
    /// is no reason to refuse.
    #[test]
    fn rev3_a_gps_track_without_an_id_is_refused() {
        let cut = |nth: usize| {
            let mut f = super::rev3::layout_for_test(b"meta", 0x02_0010);
            let t = box_at(&f, b"tkhd", nth);
            f[t.start..t.start + 4].copy_from_slice(&20u32.to_be_bytes());
            f[t.start + 20..t.start + 28].copy_from_slice(&[0, 0, 0, (t.len() - 20) as u8, b'f', b'r', b'e', b'e']);
            f
        };
        assert!(strip_for_send("mp4", cut(1)).is_err());
        let out = strip_for_send("mp4", cut(0)).expect("strips");
        assert!(!holds(&out, b"+48.8584"));
    }

    /// A GPS track's `moof` runs count against the file's budget like its
    /// samples: runs laid over each other cannot zero the file again and
    /// again (HOL-SEC-269, HOL-SEC-305).
    #[test]
    fn rev3_overlapping_moof_runs_are_refused() {
        let file = |runs: usize| {
            let ftyp = bx(b"ftyp", b"iso5\0\0\0\0iso5");
            let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat());
            let trak = bx(b"trak", &[full(b"tkhd", 0, &[&[0u8; 8][..], &[0, 0, 0, 1]].concat()), bx(b"mdia", &hdlr)].concat());
            let moov = bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), trak].concat());
            // Every run starts at the moof and runs to the end of the file.
            let moof = |tail: u32| {
                let tfhd = bx(b"tfhd", &[&0x02_0010u32.to_be_bytes()[..], &[0, 0, 0, 1], &tail.to_be_bytes()].concat());
                let trun = bx(b"trun", &[&1u32.to_be_bytes()[..], &1u32.to_be_bytes(), &0u32.to_be_bytes()].concat());
                bx(b"moof", &[full(b"mfhd", 0, &[0, 0, 0, 1]), bx(b"traf", &[tfhd, trun.repeat(runs)].concat())].concat())
            };
            let mdat = bx(b"mdat", &[0x55; 8192]);
            let tail = (moof(0).len() + mdat.len()) as u32;
            [ftyp, moov, moof(tail), mdat].concat()
        };
        assert!(strip_for_send("mp4", file(1)).is_ok(), "one run covers the tail once");
        assert!(strip_for_send("mp4", file(4)).is_err(), "four runs over the same bytes");
    }

    fn mkv_with_attachments(files: &[Vec<u8>]) -> Vec<u8> {
        let header = ebml(&[0x1A, 0x45, 0xDF, 0xA3], &ebml(&[0x42, 0x82], b"matroska"));
        let tracks = ebml(&[0x16, 0x54, 0xAE, 0x6B], &ebml(&[0xAE], &ebml(&[0xD7], &[1])));
        let attachments = ebml(&[0x19, 0x41, 0xA4, 0x69], &files.concat());
        let cluster = ebml(&[0x1F, 0x43, 0xB6, 0x75], &[ebml(&[0xE7], &[0]), ebml(&[0xA3], b"\x81\0\0\x80FRAME")].concat());
        [header, ebml(&[0x18, 0x53, 0x80, 0x67], &[tracks, attachments, cluster].concat())].concat()
    }

    fn attached(name: &[u8], mime: Option<&[u8]>, data: &[u8]) -> Vec<u8> {
        let mut kids = ebml(&[0x46, 0x6E], name);
        if let Some(m) = mime {
            kids.extend(ebml(&[0x46, 0x60], m));
        }
        kids.extend(ebml(&[0x46, 0x5C], data));
        ebml(&[0x61, 0xA7], &kids)
    }

    /// Vitalik's call on HOL-SEC-306: Matroska fonts (by media type, or by
    /// name when the type says nothing) and Chapters stay; every other attached
    /// file, a picture with its Exif above all, becomes Void.
    #[test]
    fn rev3_an_mkv_image_attachment_is_still_voided() {
        let font = attached(b"Typeset.ttf", Some(b"font/ttf"), b"TRUETYPE-FONT-BYTES");
        let cover = attached(b"cover.jpg", Some(b"image/jpeg"), LOCATION);
        let mkv = mkv_with_attachments(&[font.clone(), cover.clone()]);
        let at = nth(&mkv, &cover, 0);
        let mut want = mkv.clone();
        void(&mut want, at, at + cover.len());
        assert_eq!(strip_for_send("mkv", mkv).unwrap(), want, "only the picture goes");
        for (name, mime, kept) in [
            (&b"a.otf"[..], Some(&b"application/vnd.ms-opentype"[..]), true),
            (b"a.TTF", Some(b"application/octet-stream"), true),
            (b"a.ttf", None, true),
            (b"a.woff2", Some(b"APPLICATION/X-TRUETYPE-FONT"), true),
            (b"a.ttf", Some(b"image/png"), false),
            (b"a.bin", Some(b"application/octet-stream"), false),
            (b"a.jpg", None, false),
            (b"notes.txt", Some(b"text/plain"), false),
            (b"a.ttf\0\0", Some(b"application/octet-stream\0"), true),
            (b"a.otf", Some(b"application/x-font-otf; charset=binary"), true),
        ] {
            let mkv = mkv_with_attachments(&[attached(name, mime, LOCATION)]);
            let out = strip_for_send("mkv", mkv.clone()).unwrap();
            assert_eq!(out == mkv, kept, "{}", String::from_utf8_lossy(name));
            assert_eq!(holds(&out, LOCATION), kept);
        }
    }

    /// The same rules on real files ffmpeg wrote (with its CRC-32 elements):
    /// the cover's Exif goes, the font and both chapters stay.
    #[test]
    fn rev3_a_real_mkv_keeps_its_font_and_chapters_and_loses_its_cover() {
        let mkv = fixture("font_and_cover.mkv");
        let out = strip_for_send("mkv", mkv.clone()).expect("strips");
        assert_eq!(out.len(), mkv.len());
        assert!(!holds(&out, LOCATION) && !holds(&out, b"image/jpeg"), "the cover left with the file");
        assert!(holds(&out, b"TRUETYPE-FONT-BYTES") && holds(&out, b"font/ttf"), "the font was voided");
        assert!(holds(&out, b"Opening") && holds(&out, b"Part A"), "the chapters were voided");
        strip_matroska(&mut out.clone()).expect("the voided file still walks");
        // The Attachments element's CRC-32 no longer matches, so it goes too.
        let crc = nth(&mkv, &[0x19, 0x41, 0xA4, 0x69], 1) + 6;
        assert_eq!((mkv[crc], out[crc]), (0xBF, 0xEC));
        let fonts = fixture("fonts_chapters.mkv");
        let out = strip_for_send("mkv", fonts.clone()).expect("strips");
        assert!(holds(&out, b"TRUETYPE-FONT-BYTES") && holds(&out, b"Opening"));
        let at = nth(&fonts, &[0x19, 0x41, 0xA4, 0x69], 1);
        assert_eq!(out[at..at + 0x97 + 6], fonts[at..at + 0x97 + 6], "nothing voided, its CRC-32 stays");
    }

    // HOL-SEC-308: motion photos. The made samples are a sips HEIC and JPEG
    // with an ffmpeg clip whose `udta` names LOCATION: in a top-level `mpvd`
    // box (Samsung and Google HEIC), and appended after the JPEG's end with
    // Google's Motion Photo XMP (Pixel).

    /// A motion HEIC's still, its `mpvd` header and the clip it holds.
    fn motion_parts(d: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let at = box_at(d, b"mpvd", 0).start;
        // Google writes the box with a 64-bit size.
        let b = next_box(d, at, d.len(), true).unwrap().unwrap();
        (d[..b.start].to_vec(), d[b.start..b.body].to_vec(), d[b.body..b.end].to_vec())
    }

    /// Where a motion JPEG's appended clip starts.
    fn clip_start(jpg: &[u8]) -> usize {
        nth(jpg, b"ftyp", 0) - 4
    }

    #[test]
    fn a_heic_motion_photo_clip_loses_its_location() {
        let heic = fixture("motion_photo.heic");
        assert!(holds(&heic, LOCATION), "precondition: the clip names a place");
        let (still, head, clip) = motion_parts(&heic);
        let want = [strip_for_send("heic", still).unwrap(), head, strip_for_send("mp4", clip).unwrap()].concat();
        let out = strip_for_send("heic", heic.clone()).expect("strips");
        assert!(!holds(&out, LOCATION), "the clip's location is gone");
        assert_eq!(out, want, "only the clip's metadata changes");
        assert_eq!(strip_for_send("heic", out.clone()).unwrap(), out, "stripping twice changes nothing");
        // A clip's offsets count from its own start: its GPS samples, listed
        // in its tables or in fragment runs, are zeroed where they lie.
        for clip in [mp4_with_location(), fragmented_mp4_with_gps(0).0, fragmented_mp4_with_gps(2).0] {
            let d = [heic_with_gps(), bx(b"mpvd", &clip)].concat();
            let want = [strip_for_send("heic", heic_with_gps()).unwrap(), bx(b"mpvd", &strip_for_send("mp4", clip).unwrap())].concat();
            assert_eq!(strip_for_send("heic", d).unwrap(), want);
        }
    }

    /// A real motion photo without a location: androidx/media's test file
    /// `libraries/test_data/src/test/assets/media/heif/sample_MP.heic`
    /// (Apache-2.0). It strips, its clip as a video, and nothing else changes.
    #[test]
    fn a_real_heic_motion_photo_strips_its_clip_as_a_video() {
        let heic = fixture("androidx_sample_MP.heic");
        let (still, head, clip) = motion_parts(&heic);
        let movie = strip_for_send("mp4", clip.clone()).expect("the clip strips as a video");
        assert_ne!(movie, clip, "the clip's times are zeroed");
        let want = [strip_for_send("heic", still).unwrap(), head, movie].concat();
        assert_eq!(strip_for_send("heic", heic).expect("strips"), want);
    }

    #[test]
    fn a_motion_clip_that_does_not_parse_is_refused() {
        let mut cut = mp4_with_location();
        cut.truncate(cut.len() - 30);
        let no_movie = [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", LOCATION)].concat();
        for clip in [Vec::new(), LOCATION.to_vec(), no_movie, cut] {
            assert!(strip_for_send("heic", [heic_with_gps(), bx(b"mpvd", &clip)].concat()).is_err());
        }
    }

    /// The clip's samples and the photo's Exif extents share the one budget a
    /// file has (HOL-SEC-269): each may cover the file twice, not both.
    #[test]
    fn a_motion_clip_shares_the_photos_budget() {
        let s = 1u32 << 20;
        let file = |pad: usize, chunks: u32, sample: u32, extents: u16, len: u32| {
            let clip = mp4_with_shared_chunk_offsets(chunks, sample);
            [heic_with_overlapping_exif_extents(1, extents, len, pad), bx(b"mpvd", &clip)].concat()
        };
        assert!(strip_for_send("heic", file(16, 2, s, 1, 1)).is_ok(), "the clip twice");
        assert!(strip_for_send("heic", file(s as usize, 1, 1, 3, s * 2 / 3)).is_ok(), "the Exif twice");
        assert!(strip_for_send("heic", file(16, 2, s, 3, s * 2 / 3)).is_err(), "both twice");
    }

    #[test]
    fn a_jpeg_motion_photo_leaves_as_its_still_alone() {
        let jpg = fixture("motion_photo.jpg");
        assert!(holds(&jpg, LOCATION) && holds(&jpg, b"GCamera:MicroVideoOffset"), "precondition");
        let still = jpg[..clip_start(&jpg)].to_vec();
        let alone = strip_for_send("jpg", still.clone()).unwrap();
        assert!(!holds(&alone, b"MicroVideo"), "the XMP naming the clip goes");
        assert_eq!(strip_for_send("jpg", jpg.clone()).unwrap(), alone, "Pixel: nothing after the picture's end leaves");
        // Samsung's shape: a marker, the clip, and a trailer indexing both.
        let samsung = [&still[..], b"MotionPhoto_Data", &jpg[clip_start(&jpg)..], b"\0\0\0\0SEFH\0\0\0\0SEFT"].concat();
        assert_eq!(strip_for_send("jpg", samsung.clone()).unwrap(), alone, "Samsung");
        // The photo path converts it, and the decode keeps only pixels.
        for d in [jpg, samsung] {
            let (webp, ..) = crate::node::image_convert::convert_to_webp_with_quality(&d, Default::default()).expect("converts");
            assert!(!holds(&webp, LOCATION) && !holds(&webp, b"ftyp"));
        }
    }

    /// A HEIC or JPEG without a clip strips to the bytes it gave before
    /// HOL-SEC-308 (digests taken on 539f05d5).
    #[test]
    fn a_photo_without_a_clip_strips_as_before() {
        let digest = |ext: &str, d: Vec<u8>| hex::encode(<sha2::Sha256 as sha2::Digest>::digest(strip_for_send(ext, d).unwrap()));
        let heic = fixture("motion_photo.heic");
        let jpg = fixture("motion_photo.jpg");
        let got = (digest("heic", motion_parts(&heic).0), digest("jpg", jpg[..clip_start(&jpg)].to_vec()));
        assert_eq!(got, ("b480913dc67850a0c51c609a9759d202c26f855161a6898907b814e3eb9af770".into(), "e3d0f3642e03fdb04b074620b3a531a70a410ceb1b7f609b60246ba703154b2e".into()));
    }

    /// A motion photo received and sent on leaves without its clip's location.
    #[test]
    fn a_forwarded_motion_photo_loses_its_clips_location() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        for name in ["motion_photo.heic", "motion_photo.jpg"] {
            let path = dir.path().join(name);
            std::fs::write(&path, fixture(name)).expect("write");
            assert!(!holds(&read_for_send(&path).expect(name), LOCATION), "{name}");
        }
    }

    // HOL-SEC-309: Samsung's `sefd` box closes its videos, its motion photos'
    // clips and its HEIC photos. It holds the capture time, the mobile country
    // code, a hash of the original path, edit history and embedded pictures,
    // sound and depth maps; the strip frees the whole box.

    /// A `free` box as long as `b`, which every strip leaves alone.
    fn padding_like(b: &[u8]) -> Vec<u8> {
        [&b[..4], b"free", &vec![0; b.len() - 8]].concat()
    }

    fn holds_sef(d: &[u8]) -> bool {
        [SEF_TIME, b"MCC_Data", b"Original_Path_Hash_Key", b"SEFT", b"sefd"].iter().any(|n| holds(d, n))
    }

    #[test]
    fn a_samsung_sef_box_becomes_padding() {
        let (sef, pad) = (samsung_sef(), padding_like(&samsung_sef()));
        let out = strip_for_send("mp4", samsung_mp4()).expect("strips");
        assert!(!holds_sef(&out), "the capture time and country code are gone");
        assert_eq!(out, [strip_for_send("mp4", mp4_with_location()).unwrap(), pad.clone()].concat(), "only that box changes");
        assert_eq!(strip_for_send("mp4", out.clone()).unwrap(), out, "stripping twice changes nothing");
        // Its content is never read: an odd or empty one goes the same way.
        for odd in [bx(b"sefd", &[]), bx(b"sefd", b"not a trailer")] {
            let want = [strip_for_send("mp4", mp4_with_location()).unwrap(), padding_like(&odd)].concat();
            assert_eq!(strip_for_send("mp4", [mp4_with_location(), odd].concat()).unwrap(), want);
        }
        // Inside the movie box too.
        let movie = |b: &[u8]| [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), b.to_vec()].concat())].concat();
        assert_eq!(strip_for_send("mov", movie(&sef)).unwrap(), movie(&pad), "a sefd in moov");
    }

    #[test]
    fn a_samsung_photo_and_its_clip_lose_their_sef_box() {
        let (sef, pad) = (samsung_sef(), padding_like(&samsung_sef()));
        let photo = strip_for_send("heic", heic_with_gps()).unwrap();
        let out = strip_for_send("heic", [heic_with_gps(), sef.clone()].concat()).expect("strips");
        assert_eq!(out, [photo, pad.clone()].concat(), "a HEIC's own sefd");
        // A motion photo's clip closes with one, as the S22 Ultra writes it.
        let clip = |s: &[u8]| [mp4_with_location(), s.to_vec()].concat();
        let want = strip_for_send("heic", [heic_with_gps(), bx(b"mpvd", &clip(&pad))].concat()).unwrap();
        let out = strip_for_send("heic", [heic_with_gps(), bx(b"mpvd", &clip(&sef))].concat()).expect("strips");
        assert!(!holds_sef(&out));
        assert_eq!(out, want, "a clip's sefd");
        let (still, _, real_clip) = motion_parts(&fixture("motion_photo.heic"));
        let samsung = [still.clone(), bx(b"mpvd", &[real_clip.clone(), sef].concat())].concat();
        let want = strip_for_send("heic", [still, bx(b"mpvd", &[real_clip, pad].concat())].concat()).unwrap();
        assert_eq!(strip_for_send("heic", samsung).unwrap(), want, "the made motion photo");
    }

    /// A Samsung video or photo received and sent on leaves without it.
    #[test]
    fn a_forwarded_samsung_file_loses_its_sef_box() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let clip = bx(b"mpvd", &samsung_mp4());
        for (name, d) in [("video.mp4", samsung_mp4()), ("photo.heic", [heic_with_gps(), clip].concat())] {
            let path = dir.path().join(name);
            std::fs::write(&path, d).expect("write");
            assert!(!holds_sef(&read_for_send(&path).expect(name)), "{name}");
        }
    }

    // HOL-SEC-310: a `meta` box the movie walk frees can name Exif and XMP
    // items whose bytes lie in `mdat`, where freeing the box left them.

    const EVERY_PLACE: [ItemsIn; 9] = [
        ItemsIn::Top,
        ItemsIn::QuickTimeTop,
        ItemsIn::Moov,
        ItemsIn::Trak,
        ItemsIn::GpsTrak,
        ItemsIn::Mdia,
        ItemsIn::Udta,
        ItemsIn::UdtaTop,
        ItemsIn::Meco,
    ];

    /// `d` with the `nth` Exif item's bytes and the XMP packet zeroed by hand.
    fn items_zeroed(d: &[u8], nth_exif: usize) -> Vec<u8> {
        let mut d = d.to_vec();
        let e = nth(&d, b"\0\0\0\x06Exif", nth_exif);
        d[e..e + 10 + exif_with_gps(1).len()].fill(0);
        let x = nth(&d, XMP_PACKET, 0);
        d[x..x + XMP_PACKET.len()].fill(0);
        d
    }

    fn leaks(d: &[u8]) -> bool {
        holds(d, LOCATION) || holds(d, b"\0\0\0\x06Exif") || holds(d, b"<x:xmpmeta")
    }

    #[test]
    fn the_items_a_freed_meta_names_lose_their_bytes() {
        for at in EVERY_PLACE {
            let seq = heif_sequence(at);
            assert!(leaks(&seq), "precondition {at:?}");
            // A video holding the same movie.
            let video = video_with_items(at);
            let want = strip_for_send("mp4", items_zeroed(&video, 0)).unwrap();
            let out = strip_for_send("mp4", video.clone()).expect("strips");
            assert!(!leaks(&out), "as a video, {at:?}");
            assert_eq!(out, want, "only the items' bytes change, {at:?}");
            assert_eq!(out.len(), video.len());
            assert_eq!(holds(&out, b"HEVC-FRAME"), !matches!(at, ItemsIn::GpsTrak), "a GPS track's samples go, {at:?}");
            // The sequence under a video's name is cleaned as the HEIF it is
            // (HOL-SEC-283); a top-level list laid out as QuickTime's is no HEIF's.
            if !matches!(at, ItemsIn::QuickTimeTop) {
                let out = strip_for_send("mp4", seq.clone()).expect("strips");
                assert!(!leaks(&out), "a sequence named .mp4, {at:?}");
                assert_eq!(Ok(out), strip_for_send("heic", seq.clone()));
            }
            // As a motion photo's clip, its offsets counted from its own start,
            // walked as a movie.
            let mut want = items_zeroed(&seq, 0);
            strip_video(&mut want).unwrap();
            let photo = [heic_with_gps(), bx(b"mpvd", &seq)].concat();
            let want = [strip_for_send("heic", heic_with_gps()).unwrap(), bx(b"mpvd", &want)].concat();
            assert_eq!(strip_for_send("heic", photo).unwrap(), want, "as a clip, {at:?}");
            // As the movie of a HEIF beside its own item list.
            if !matches!(at, ItemsIn::Top | ItemsIn::QuickTimeTop) {
                let still = heic_with_gps();
                let heif = [still.clone(), movie_with_items(still.len(), at)].concat();
                let out = strip_for_send("heic", heif.clone()).expect("strips");
                assert!(!holds(&out, LOCATION) && !holds(&out, b"<x:xmpmeta"), "a HEIF's movie, {at:?}");
                assert_eq!(out, strip_for_send("heic", items_zeroed(&heif, 1)).unwrap(), "a HEIF's movie, {at:?}");
            }
            // An item list that does not parse refuses, as a HEIF's own does.
            let mut bad = video.clone();
            let sizes = nth(&bad, b"iloc", 0) + 8;
            assert_eq!(bad[sizes], 0x44, "precondition {at:?}");
            bad[sizes] = 0x33;
            assert!(strip_for_send("mp4", bad).is_err(), "{at:?}");
        }
        // Stripping twice changes nothing.
        let once = strip_for_send("mp4", video_with_items(ItemsIn::Trak)).unwrap();
        assert_eq!(strip_for_send("mp4", once.clone()).unwrap(), once);
    }

    /// A clip inside a clip, or in a file sent as a video, plays nowhere: it
    /// becomes padding.
    #[test]
    fn a_clip_inside_a_movie_becomes_padding() {
        let inner = bx(b"mpvd", &mp4_with_location());
        let movie = strip_for_send("mp4", mp4_with_location()).unwrap();
        let video = [mp4_with_location(), inner.clone()].concat();
        assert_eq!(strip_for_send("mp4", video).unwrap(), [movie.clone(), padding_like(&inner)].concat());
        let photo = [heic_with_gps(), bx(b"mpvd", &[mp4_with_location(), inner.clone()].concat())].concat();
        let want = [strip_for_send("heic", heic_with_gps()).unwrap(), bx(b"mpvd", &[movie, padding_like(&inner)].concat())].concat();
        assert_eq!(strip_for_send("heic", photo).unwrap(), want);
    }

    /// A HEIF still holding the start of an Exif block or an XMP packet where
    /// no walk reaches refuses the file; its own item list's names do not.
    #[test]
    fn exif_or_xmp_the_heif_walk_does_not_reach_refuses_the_file() {
        let still = heic_with_gps();
        let exif = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif_with_gps(1)].concat();
        let mut deeper = heif_sequence(ItemsIn::Mdia);
        let m = nth(&deeper, b"mdia", 0);
        deeper[m..m + 4].copy_from_slice(b"minf");
        let xml_only = |inner: &[u8]| {
            let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"pict", &[0; 13]].concat());
            [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), full(b"meta", 0, &[hdlr, bx(b"xml ", inner)].concat())].concat()
        };
        let utf16: Vec<u8> = "<?xpacket begin".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let xmp_first = {
            let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"pict", &[0; 13]].concat());
            let iinf = full(b"iinf", 0, &[&[0, 1][..], &full(b"infe", 2, &[&[0, 1, 0, 0][..], b"hvc1", b"\0"].concat())].concat());
            [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), full(b"meta", 0, &[hdlr, bx(b"xml ", XMP_PACKET), iinf].concat())].concat()
        };
        let cases: [(&str, Vec<u8>); 8] = [
            ("XMP before the item list", xmp_first),
            ("a second item list", [still.clone(), movie_with_items(still.len(), ItemsIn::Top)].concat()),
            ("a JPEG in mdat", [still.clone(), bx(b"mdat", &jpeg_with_gps(1))].concat()),
            ("an Exif block no item names", [still.clone(), bx(b"mdat", &exif)].concat()),
            ("XMP in an xml box", xml_only(XMP_PACKET)),
            ("UTF-16 XMP in an xml box", xml_only(&utf16)),
            ("a clip's meta deeper than the walk", [still.clone(), bx(b"mpvd", &deeper)].concat()),
            ("a clip's Exif block no item names", [still.clone(), bx(b"mpvd", &[mp4_with_location(), bx(b"mdat", &exif)].concat())].concat()),
        ];
        for (name, d) in cases {
            assert!(strip_for_send("heic", d).is_err(), "{name}");
        }
        assert!(holds(&still, b"Exif\0"), "precondition: the item list names its Exif item");
        assert!(strip_for_send("heic", still).is_ok());
        assert!(strip_for_send("heic", xml_only(b"<note/>")).is_ok(), "an xml box without XMP");
    }

    /// A movie's item list is read only inside its own `iloc`: a list whose
    /// count runs past its box refuses, where many of them each reading on
    /// through the file took lists times the file.
    #[test]
    fn many_item_lists_cost_what_the_file_holds() {
        let infe = full(b"infe", 2, &[&[0, 1, 0, 0][..], b"Exif", b"\0"].concat());
        let iinf = full(b"iinf", 0, &[&[0, 1][..], &infe].concat());
        let meta = full(b"meta", 0, &[iinf.clone(), full(b"iloc", 0, &[0, 0, 0xFF, 0xFF])].concat());
        let movie = [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &full(b"mvhd", 0, &[0; 96]))].concat();
        let file = [movie.clone(), meta.repeat(50_000), bx(b"free", &vec![0; 400_000])].concat();
        assert_eq!(within(20, move || strip_for_send("mp4", file).is_err()), Some(true));
        // One such list, its entries inside its box, strips.
        let fits = full(b"meta", 0, &[iinf, full(b"iloc", 0, &[0, 0, 0, 1, 0, 1, 0, 0, 0, 0])].concat());
        assert!(strip_for_send("mp4", [movie, fits].concat()).is_ok());
    }

    /// `head` then an `mdat` holding an Exif block, a `meta` naming it whose
    /// `iloc` counts `entries` (one is written; a second is read from the
    /// zeroed `free` box after the list), then that box.
    fn item_table_of(head: Vec<u8>, entries: u8) -> Vec<u8> {
        let exif = [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif_with_gps(1)].concat();
        let at = (head.len() + 8) as u32;
        let infe = full(b"infe", 2, &[&[0, 2, 0, 0][..], b"Exif", b"\0"].concat());
        let entry = [&[0, 2, 0, 0, 0, 0][..], &at.to_be_bytes(), &[0, 1], &0u32.to_be_bytes(), &(exif.len() as u32).to_be_bytes()].concat();
        let iloc = full(b"iloc", 1, &[&[0x44, 0x40, 0, entries][..], &entry].concat());
        let meta = full(b"meta", 0, &[full(b"iinf", 0, &[&[0, 1][..], &infe].concat()), iloc].concat());
        [head, bx(b"mdat", &exif), meta, bx(b"free", &[0; 16])].concat()
    }

    /// A movie's item table running past its `iloc` refuses the file; a
    /// HEIF's own reads on as 0.14 read it.
    #[test]
    fn an_item_table_past_its_box_refuses_only_inside_a_movie() {
        let movie = || [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"moov", &full(b"mvhd", 0, &[0; 96]))].concat();
        let fits = strip_for_send("mp4", item_table_of(movie(), 1)).expect("precondition: a table inside its box strips");
        assert!(!holds(&fits, LOCATION));
        assert!(strip_for_send("mp4", item_table_of(movie(), 2)).is_err());
        let heif = strip_for_send("heic", item_table_of(bx(b"ftyp", b"heic\0\0\0\0mif1heic"), 2)).expect("a HEIF's own table");
        assert!(!holds(&heif, LOCATION));
    }

    /// A HEIF sequence or motion photo received and sent on leaves without the
    /// items its movie's `meta` names.
    #[test]
    fn a_forwarded_sequence_loses_its_movies_items() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let photo = [heic_with_gps(), bx(b"mpvd", &heif_sequence(ItemsIn::Top))].concat();
        for (name, d) in [("seq.mp4", heif_sequence(ItemsIn::Moov)), ("motion.heic", photo)] {
            let path = dir.path().join(name);
            std::fs::write(&path, d).expect("write");
            assert!(!holds(&read_for_send(&path).expect(name), LOCATION), "{name}");
        }
    }
    // ── HOL-SEC-310 round 2: item lists the walk could not read ─────────────

    fn exif_block() -> Vec<u8> {
        [&[0u8, 0, 0, 6][..], b"Exif\0\0", &exif_with_gps(1)].concat()
    }

    fn exif_infe(id: u8) -> Vec<u8> {
        full(b"infe", 2, &[&[0, id, 0, 0][..], b"Exif", b"\0"].concat())
    }

    /// An `iloc` (version 1, 4-byte offsets and lengths) placing one extent per
    /// item.
    fn one_extent_iloc(items: &[(u8, u32, usize)]) -> Vec<u8> {
        let mut body = vec![0x44, 0x00, 0, items.len() as u8];
        for (id, at, len) in items {
            body.extend_from_slice(&[0, *id, 0, 0, 0, 0, 0, 1]);
            body.extend_from_slice(&at.to_be_bytes());
            body.extend_from_slice(&(*len as u32).to_be_bytes());
        }
        full(b"iloc", 1, &body)
    }

    fn pict_hdlr() -> Vec<u8> {
        full(b"hdlr", 0, &[&[0u8; 4][..], b"pict", &[0; 13]].concat())
    }

    /// An mp4 holding no tracks: `ftyp`, a `moov` ending with the first box
    /// `build` gives, the second at the top, then an `mdat` of `payload`, whose
    /// offset `build` is handed.
    fn mp4_holding(payload: &[u8], build: impl Fn(u32) -> (Vec<u8>, Vec<u8>)) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0isom");
        let mvhd = full(b"mvhd", 0, &[0; 96]);
        let lay = |at: u32| {
            let (in_moov, top) = build(at);
            [ftyp.clone(), bx(b"moov", &[mvhd.clone(), in_moov].concat()), top].concat()
        };
        let head = lay(0).len() + 8;
        [lay(head as u32), bx(b"mdat", payload)].concat()
    }

    /// An ISO `meta` naming one Exif item at `at`, then `tail`.
    fn exif_meta(at: u32, tail: &[u8]) -> Vec<u8> {
        let iinf = full(b"iinf", 0, &[&[0, 1][..], &exif_infe(1)].concat());
        full(b"meta", 0, &[pict_hdlr(), iinf, one_extent_iloc(&[(1, at, exif_block().len())]), tail.to_vec()].concat())
    }

    /// A `udta` that ends in QuickTime's 32-bit zero still has its item list
    /// read, so the Exif item it names loses its bytes.
    #[test]
    fn a_udta_ending_in_quicktimes_terminator_loses_its_items() {
        let movie = |end: &[u8]| mp4_holding(&exif_block(), |at| (bx(b"udta", &[exif_meta(at, b""), end.to_vec()].concat()), vec![]));
        for ext in ["mp4", "mov"] {
            let d = movie(&[0, 0, 0, 0]);
            assert!(holds(&d, LOCATION), "precondition");
            let out = strip_for_send(ext, d).expect("strips");
            assert!(!holds(&out, LOCATION), "{ext}");
            let plain = strip_for_send(ext, movie(b"")).expect("strips");
            assert!(!holds(&plain, LOCATION), "{ext}: without the terminator");
        }
    }

    /// A `udta`, `meta` or `meco` naming an item list (`iinf`) the walk cannot
    /// parse or does not read refuses the file.
    #[test]
    fn an_item_list_the_walk_cannot_read_refuses_the_file() {
        let cases: [(&str, Vec<u8>); 6] = [
            ("a udta holding a read list and one a level deeper", mp4_holding(&exif_block(), |at| {
                (bx(b"udta", &[exif_meta(8, b""), bx(b"udta", &exif_meta(at, b""))].concat()), vec![])
            })),
            ("a meta with 4 bytes past its boxes", mp4_holding(&exif_block(), |at| (exif_meta(at, &[0, 0, 0, 0]), vec![]))),
            ("a meta at the top with junk past it", mp4_holding(&exif_block(), |at| (vec![], exif_meta(at, &[1, 2, 3])))),
            ("a udta with junk past its meta", mp4_holding(&exif_block(), |at| (bx(b"udta", &[exif_meta(at, b""), vec![9, 9, 9]].concat()), vec![]))),
            ("a meta a level deeper in udta", mp4_holding(&exif_block(), |at| (bx(b"udta", &bx(b"udta", &exif_meta(at, b""))), vec![]))),
            ("a list inside another box of a meta", mp4_holding(&exif_block(), |at| {
                let inner = full(b"meta", 0, &[pict_hdlr(), bx(b"dinf", &exif_meta(at, b""))].concat());
                (inner, vec![])
            })),
        ];
        for (name, d) in cases {
            assert!(holds(&d, LOCATION), "precondition: {name}");
            assert!(strip_for_send("mp4", d).is_err(), "{name}");
        }
        // Without the damage, each strips.
        let fine = mp4_holding(&exif_block(), |at| (exif_meta(at, b""), vec![]));
        assert!(!holds(&strip_for_send("mp4", fine).expect("strips"), LOCATION));
    }

    /// A list holding a second `iinf` or `iloc`, in a movie or a HEIF, or a
    /// HEIF with a second top-level item list, refuses the file: the clean
    /// reads one of each.
    #[test]
    fn a_second_item_table_refuses_the_file() {
        // The first `iloc` places the Exif item on one harmless byte; the
        // second places it where it lies.
        let in_movie = |second_iinf: bool| {
            mp4_holding(&exif_block(), |at| {
                let iinf = full(b"iinf", 0, &[&[0, 1][..], &exif_infe(1)].concat());
                let tables = if second_iinf {
                    [iinf.clone(), iinf, one_extent_iloc(&[(1, at, exif_block().len())])].concat()
                } else {
                    [iinf, one_extent_iloc(&[(1, 8, 1)]), one_extent_iloc(&[(1, at, exif_block().len())])].concat()
                };
                (full(b"meta", 0, &[pict_hdlr(), tables].concat()), vec![])
            })
        };
        assert!(strip_for_send("mp4", in_movie(false)).is_err(), "a second iloc in a movie");
        assert!(strip_for_send("mp4", in_movie(true)).is_err(), "a second iinf in a movie");
        // HEIFs whose metadata carries no mark the leftover check knows: a
        // bare-TIFF Exif, or UTF-16 XMP that names no namespace.
        let tiff = [&[0u8, 0, 0, 0][..], &exif_with_gps(1)].concat();
        let utf16: Vec<u8> = "<x:xmpmeta>".encode_utf16().flat_map(|c| c.to_le_bytes()).chain(LOCATION.iter().copied()).collect();
        let infe = |id: u8, t: &[u8; 4], rest: &[u8]| full(b"infe", 2, &[&[0, id, 0, 0][..], t, b"\0", rest].concat());
        let list = |entries: &[Vec<u8>]| full(b"iinf", 0, &[&[0, entries.len() as u8][..], &entries.concat()].concat());
        let xmp_infe = || infe(2, b"mime", b"application/rdf+xml\0");
        let heif = |payload: &[u8], tables: &dyn Fn(u32) -> Vec<u8>| {
            let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
            let head = ftyp.len() + tables(0).len() + 8;
            [ftyp, tables(head as u32), bx(b"mdat", &[b"PICT".as_slice(), payload].concat())].concat()
        };
        let primary = |kids: Vec<u8>| full(b"meta", 0, &[pict_hdlr(), full(b"pitm", 0, &[0, 1]), kids].concat());
        let cases: [(&str, Vec<u8>, usize); 3] = [
            ("a second iloc", heif(&tiff, &|at| {
                let names = list(&[infe(1, b"hvc1", b""), infe(2, b"Exif", b"")]);
                primary([names, one_extent_iloc(&[(1, at, 4), (2, at, 1)]), one_extent_iloc(&[(2, at + 4, tiff.len())])].concat())
            }), tiff.len()),
            ("a second iinf", heif(&utf16, &|at| {
                let names = [list(&[infe(1, b"hvc1", b"")]), list(&[xmp_infe()])].concat();
                primary([names, one_extent_iloc(&[(1, at, 4), (2, at + 4, utf16.len())])].concat())
            }), utf16.len()),
            ("a second meta", heif(&utf16, &|at| {
                let first = primary([list(&[infe(1, b"hvc1", b"")]), one_extent_iloc(&[(1, at, 4)])].concat());
                let second = full(b"meta", 0, &[pict_hdlr(), list(&[xmp_infe()]), one_extent_iloc(&[(2, at + 4, utf16.len())])].concat());
                [first, second].concat()
            }), utf16.len()),
        ];
        for (name, d, tail) in cases {
            assert!(holds(&d, LOCATION) && !metadata_left(&d[d.len() - tail..]), "precondition: no mark, {name}");
            assert!(strip_for_send("heic", d).is_err(), "{name}");
        }
    }

    /// An XMP item named by a version 0 or 1 `infe` (a content type alone)
    /// loses its bytes.
    #[test]
    fn an_xmp_item_named_by_an_early_entry_loses_its_bytes() {
        for v in [0u8, 1] {
            let d = mp4_holding(XMP_PACKET, |at| {
                let infe = full(b"infe", v, &[&[0, 1, 0, 0][..], b"\0", b"application/rdf+xml\0", b"\0"].concat());
                let iinf = full(b"iinf", 0, &[&[0, 1][..], &infe].concat());
                (full(b"meta", 0, &[pict_hdlr(), iinf, one_extent_iloc(&[(1, at, XMP_PACKET.len())])].concat()), vec![])
            });
            assert!(holds(&d, LOCATION), "precondition");
            let out = strip_for_send("mp4", d.clone()).expect("strips");
            assert!(!holds(&out, LOCATION), "version {v}");
            assert_eq!(out.len(), d.len());
        }
    }

    /// An Exif or XMP item no `iloc` entry places refuses the file, in a movie
    /// and in a HEIF: its bytes lie wherever they lie.
    #[test]
    fn an_item_without_a_location_refuses_the_file() {
        let tiff = [&[0u8, 0, 0, 0][..], &exif_with_gps(1)].concat();
        let movie = mp4_holding(&tiff, |_| {
            let iinf = full(b"iinf", 0, &[&[0, 2][..], &exif_infe(1), &exif_infe(2)].concat());
            (full(b"meta", 0, &[pict_hdlr(), iinf, one_extent_iloc(&[(1, 0, 1)])].concat()), vec![])
        });
        assert!(strip_for_send("mp4", movie).is_err(), "a movie");
        let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        let infe = |id: u8, t: &[u8; 4]| full(b"infe", 2, &[&[0, id, 0, 0][..], t, b"\0"].concat());
        let lay = |at: u32| {
            let iinf = full(b"iinf", 0, &[&[0, 2][..], &infe(1, b"hvc1"), &infe(2, b"Exif")].concat());
            [ftyp.clone(), full(b"meta", 0, &[pict_hdlr(), full(b"pitm", 0, &[0, 1]), iinf, one_extent_iloc(&[(1, at, 4)])].concat())].concat()
        };
        let head = lay(0).len() + 8;
        let heif = [lay(head as u32), bx(b"mdat", &[b"PICT".as_slice(), &tiff].concat())].concat();
        assert!(strip_for_send("heic", heif).is_err(), "a HEIF");
    }

    /// XMP written with other prefixes than the usual ones still marks a
    /// HEIF, and a camera raw, as holding metadata the clean did not reach.
    #[test]
    fn xmp_under_any_prefixes_refuses_a_heif_or_a_raw() {
        let xmp = b"<a:xmpmeta xmlns:a='adobe:ns:meta/'><r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><r:Description/></r:RDF></a:xmpmeta>";
        let xmp_tail = |without: &[u8]| -> Vec<u8> {
            let s = String::from_utf8_lossy(xmp).replace(std::str::from_utf8(without).unwrap(), "");
            s.into_bytes()
        };
        assert!(strip_for_send("heic", heic_with_gps()).is_ok(), "precondition");
        // Each namespace alone refuses.
        for keep in [&b"http://www.w3.org/1999/02/22-rdf-syntax-ns#"[..], b"adobe:ns:meta/"] {
            let packet = xmp_tail(keep);
            assert!(strip_for_send("heic", [heic_with_gps(), bx(b"mdat", &packet)].concat()).is_err(), "HEIF without {}", String::from_utf8_lossy(keep));
        }
        let (_, nef, _) = super::hol278::cameras().into_iter().find(|c| c.0 == "nef").expect("a NEF");
        assert!(strip_for_send("nef", nef.clone()).is_ok(), "precondition");
        for keep in [&b"http://www.w3.org/1999/02/22-rdf-syntax-ns#"[..], b"adobe:ns:meta/"] {
            assert!(strip_for_send("nef", [nef.clone(), xmp_tail(keep)].concat()).is_err(), "raw without {}", String::from_utf8_lossy(keep));
        }
    }

    // ── HOL-SEC-283: a file is cleaned by what its bytes are ────────────────

    /// A video carrying an item list in its movie, branded as a plain mp4.
    fn video_with_items(at: ItemsIn) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\0\0isommp41");
        let rest = movie_with_items(ftyp.len(), at);
        [ftyp, rest].concat()
    }

    /// Every photo and video format the strip cleans, as (its usual
    /// extension, a file of it).
    fn every_format() -> Vec<(&'static str, Vec<u8>)> {
        let mut quicktime = mp4_with_location();
        quicktime[4..8].copy_from_slice(b"free");
        let avis = {
            let ftyp = bx(b"ftyp", b"avis\0\0\0\0avismsf1");
            let rest = movie_with_items(ftyp.len(), ItemsIn::Top);
            [ftyp, rest].concat()
        };
        vec![
            ("mp4", mp4_with_location()),
            ("mov", mp4_with_chunk_runs()),
            ("mov", quicktime),
            ("mp4", video_with_items(ItemsIn::Udta)),
            ("webm", webm_with_location()),
            ("avi", avi_with_location()),
            ("jpg", jpeg_with_gps(6)),
            ("png", png_with_gps()),
            ("webp", webp_with_gps(1)),
            ("heic", heic_with_gps()),
            ("heic", heif_sequence(ItemsIn::Moov)),
            ("heic", heif_sequence(ItemsIn::Top)),
            ("avif", avis),
            ("tif", super::hol277::tiff_photo_with_gps()),
            ("dng", super::hol277::dng_with_gps()),
            ("cr3", super::hol278::cr3_with_location()),
            ("orf", super::hol278::orf(true)),
        ]
    }

    fn holds_metadata(d: &[u8]) -> bool {
        holds(d, LOCATION) || holds(d, XMP_PACKET) || holds(d, b"\0\0\0\x06Exif")
    }

    /// A photo or video under a wrong name, no name, or a name the lists do
    /// not hold leaves as cleaned as under its own.
    #[test]
    fn a_photo_or_video_is_cleaned_by_its_bytes_under_any_name() {
        let names = [
            "", "bin", "dat", "txt", "pdf", "heics", "heifs", "avifs", "jfif", "jpe", "jif", "mpo", "qt", "lrv", "insv", "360",
        ];
        for (ext, d) in every_format() {
            let want = strip_for_send(ext, d.clone()).unwrap_or_else(|e| panic!(".{ext}: {e}"));
            assert!(want != d, "precondition: a .{ext} has metadata to lose");
            assert!(!holds_metadata(&want), ".{ext}");
            for name in names {
                assert_eq!(strip_for_send(name, d.clone()).as_ref(), Ok(&want), ".{ext} named .{name}");
            }
        }
        // Under another photo's or video's name the bytes decide too.
        assert_eq!(strip_for_send("mp4", heic_with_gps()), strip_for_send("heic", heic_with_gps()));
        assert_eq!(strip_for_send("heic", mp4_with_location()), strip_for_send("mp4", mp4_with_location()));
        assert_eq!(strip_for_send("mov", jpeg_with_gps(1)), strip_for_send("jpg", jpeg_with_gps(1)));
        // Pictures laid end to end each leave cleaned.
        let mpo = [jpeg_with_gps(1), jpeg_with_gps(1)].concat();
        assert!(!holds(&strip_for_send("mpo", mpo).expect("strips"), LOCATION));
    }

    /// A photo or video that does not parse is refused whatever it is named.
    #[test]
    fn a_damaged_photo_or_video_is_refused_under_any_name() {
        let mut refused = 0;
        for (ext, d) in every_format() {
            // Cut inside its last box, element, chunk or table.
            let cut = d[..d.len() - 7].to_vec();
            if strip_for_send(ext, cut.clone()).is_ok() {
                continue;
            }
            refused += 1;
            for name in ["", "bin", "heics", "jfif", "qt", "insv"] {
                assert!(strip_for_send(name, cut.clone()).is_err(), "a cut .{ext} named .{name}");
            }
        }
        assert!(refused >= 12, "precondition: most cut files are refused under their own name ({refused})");
        // A JPEG cut inside its first segment still shows its Exif.
        let jpeg = jpeg_with_gps(1);
        assert!(strip_for_send("bin", jpeg[..40].to_vec()).is_err());
        // One whose first segment is no APP segment is told by the marker
        // after it.
        let tables = [&[0xFF, 0xDB, 0, 67, 0][..], &[1; 64]].concat();
        let exif = [&[0xFF, 0xE1][..], &((LOCATION.len() + 8) as u16).to_be_bytes(), b"Exif\0\0", LOCATION].concat();
        let plain = [&[0xFF, 0xD8][..], &tables, &exif, &[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 1, 2, 0xFF, 0xD9]].concat();
        assert!(strip_for_send("bin", plain).is_ok_and(|o| !holds(&o, LOCATION)));
        // A camera raw this cannot clean, under any name.
        let mut raf = b"FUJIFILMCCD-RAW 0201FF129502X100V".to_vec();
        raf.resize(84, 0);
        raf.extend_from_slice(&[0, 0, 0, 92, 0, 0, 0, 4, 0xFF, 0xD8, 0xFF, 0xD9]);
        for magic in [&raf[..], b"IIU\0\x08\0\0\0", b"FOVb\0\0\x02\0"] {
            let raw = [magic, LOCATION].concat();
            assert!(strip_for_send("bin", raw.clone()).is_err(), "{}", String::from_utf8_lossy(magic));
            assert!(strip_for_send("", raw).is_err());
        }
    }

    /// A file holding no photo or video keeps its bytes whatever it is named,
    /// as before (a movie of sound all but its header times, since 0.16);
    /// under a photo's or video's name it is refused, as before, and under a
    /// sound movie's name since 0.15 (HOL-SEC-287).
    #[test]
    fn a_file_that_holds_no_photo_or_video_keeps_its_bytes() {
        let m4a = sound_with_tags(b"M4A ", false);
        let files: [&[u8]; 10] = [
            b"%PDF-1.7 with a location +37.7749-122.4194",
            b"PK\x03\x04\x14\0\0\0 +37.7749-122.4194",
            b"OggS\0\x02 +37.7749-122.4194",
            b"ID3\x04\0\0\0\0\0\0 +37.7749-122.4194",
            b"RIFF\x20\0\0\0WAVEfmt  +37.7749-122.4194",
            b"wide open free skip +37.7749-122.4194",
            b"Hey free stuff +37.7749-122.4194",
            b"\0\0\0\x10notf+37.7749-122.4194",
            b"BM not a bitmap +37.7749-122.4194",
            &m4a,
        ];
        for d in files {
            let kept = if d == m4a.as_slice() { super::fixtures::undated(d) } else { d.to_vec() };
            for name in ["", "bin", "txt", "heics", "heifs", "avifs", "mpo", "qt", "lrv", "insv", "360", "aac"] {
                assert_eq!(strip_for_send(name, d.to_vec()), Ok(kept.clone()), "{:?} named .{name}", &d[..8]);
            }
            let as_sound = strip_for_send("m4a", d.to_vec());
            assert_eq!(as_sound.is_ok(), d == m4a.as_slice(), "{:?} named .m4a", &d[..8]);
        }
        assert!(strip_for_send("mp4", files[0].to_vec()).is_err(), "a PDF named .mp4 is refused, as before");
        assert!(strip_for_send("heic", files[1].to_vec()).is_err(), "a zip named .heic is refused, as before");
        // JPEG's other names are photo names (HOL-SEC-289).
        for name in ["jfif", "jpe", "jif", "pjpeg", "pjp"] {
            assert!(strip_for_send(name, files[0].to_vec()).is_err(), "a PDF named .{name} is refused");
        }
        assert!(strip_for_send("mp4", m4a).is_ok(), "an m4a named .mp4 strips as a video, as before");
    }

    /// A camera raw under another name: the TIFF-based ones are cleaned as a
    /// TIFF, a CR3 or an Olympus raw as its own, the rest refused; a `.raw`
    /// holding a photo is no byte dump.
    #[test]
    fn a_camera_raw_under_another_name_is_cleaned_or_refused() {
        for (ext, raw, _) in super::hol278::cameras() {
            assert!(holds(&raw, LOCATION), "precondition .{ext}");
            if let Ok(out) = strip_for_send("bin", raw) {
                assert!(!holds(&out, LOCATION), ".{ext} named .bin");
            }
        }
        let cr3 = super::hol278::cr3_with_location();
        assert_eq!(strip_for_send("bin", cr3.clone()), strip_for_send("cr3", cr3));
        let orf = super::hol278::orf(true);
        assert_eq!(strip_for_send("", orf.clone()), strip_for_send("orf", orf));
        for photo in [png_with_gps(), webp_with_gps(1), webm_with_location(), avi_with_location(), heic_with_gps()] {
            assert!(strip_for_send("raw", photo).is_err(), "a photo named .raw");
        }
        let dump = b"\x01\x02\x03 sensor bytes".to_vec();
        assert_eq!(strip_for_send("raw", dump.clone()).unwrap(), dump, "a byte dump stays one");
    }

    /// A photo or video received and sent on under any name leaves cleaned.
    #[test]
    fn a_forwarded_photo_under_another_name_is_cleaned() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        for (name, d) in [
            ("photo.bin", heic_with_gps()),
            ("clip", mp4_with_location()),
            ("still.jfif", jpeg_with_gps(1)),
            ("burst.heics", heif_sequence(ItemsIn::Moov)),
            ("ride.insv", mp4_with_location()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, &d).expect("write");
            let out = read_for_send(&path).expect(name);
            assert!(!holds_metadata(&out), "{name}");
        }
        let path = dir.path().join("notes.qt");
        std::fs::write(&path, b"plain notes +37.7749-122.4194").expect("write");
        assert_eq!(read_for_send(&path).unwrap(), b"plain notes +37.7749-122.4194");
    }

    /// Every signature `content_of` knows, followed by plain text, under a
    /// text's name or none: the file leaves as it was. Its first bytes alone
    /// never make a file a photo (HOL-SEC-283 review, L1).
    #[test]
    fn a_text_that_starts_like_a_photo_keeps_its_bytes() {
        let signatures: &[&[u8]] = &[
            b"\x1A\x45\xDF\xA3",
            b"RIFF\x10\0\0\0AVI ",
            b"RIFF\x10\0\0\0WEBP",
            b"\xFF\xD8\xFF",
            b"\x89PNG\r\n\x1a\n",
            b"GIF87a",
            b"GIF89a",
            b"II*\0",
            b"MM\0*",
            b"II+\0",
            b"MM\0+",
            JXL_SIGNATURE,
            b"8BPS",
            b"\0\0\0\x18ftypisom",
            b"\0\0\0\x18ftypheic",
            b"\0\0\0\x18ftypcrx ",
            b"\0\0\0\x18ftypM4A ",
            b"\0\0\0\x10moov",
            b"\0\0\0\x10mdat",
            b"\0\0\0\x10wide",
            b"IIRO",
            b"IIRS",
            b"MMOR",
            b"IIU\0",
            b"FUJIFILM",
            b"FUJIFILMCCD-RAW ",
            b"FOVb",
            b"\0MRM",
            b"II\x1a\0\0\0HEAPCCDR",
        ];
        let texts: &[&[u8]] = &[
            b" is how this text starts, nothing more.\n",
            b"PG design notes\nLevel 1: the forest; level 2: the cave\n",
            // Puts a ',' and a '!' where a GIF's first block starts.
            b"1234567,! and then some words; more words.\n",
            // Name a known box where one would follow an `ftyp` or a first box.
            b"    iso2mp41for free notes, nothing more.\n",
            b"12345678the wide world of notes.\n",
            b"\n",
        ];
        for sig in signatures {
            for text in texts {
                let doc = [sig, *text].concat();
                for name in ["txt", "md", "", "bin"] {
                    assert_eq!(
                        strip_for_send(name, doc.clone()).as_deref(),
                        Ok(doc.as_slice()),
                        "{:?} named .{name}",
                        String::from_utf8_lossy(&doc)
                    );
                }
            }
        }
        // The review's own: a note on a game, a camera, a GIF.
        for (name, doc) in [
            ("txt", &b"MMORPG design notes\nLevel 1: the forest\n"[..]),
            ("md", b"FUJIFILM X100V recipes\nClassic chrome, +1 shadows\n"),
            ("txt", b"GIF89a; the format notes\nsecond line; third\n"),
            ("txt", b"8BPS is the Photoshop signature\n"),
        ] {
            assert_eq!(strip_for_send(name, doc.to_vec()).as_deref(), Ok(doc), "{}", String::from_utf8_lossy(doc));
        }
    }

    /// A GIF its bytes make one, whose blocks do not parse to the end or which
    /// holds bytes after its trailer, is refused, never cut short.
    #[test]
    fn a_gif_that_does_not_parse_is_refused_not_cut() {
        let gif = gif_with_location();
        let body = &gif[..gif.len() - 1];
        for (what, bad) in [
            ("text after the trailer", [&gif[..], b"; and a note"].concat()),
            ("a byte that starts no block", [body, b"x;"].concat()),
            ("cut inside a picture", gif[..gif.len() - 4].to_vec()),
            ("cut inside a dropped comment", [body, &[0x21, 0xFE, 200, 1, 2]].concat()),
        ] {
            for name in ["gif", "bin", ""] {
                assert!(strip_for_send(name, bad.clone()).is_err(), "{what} named .{name}");
            }
        }
        // Zero padding after the trailer stays; a GIF whose last block is whole
        // but lacks the trailer byte loses nothing more than its metadata.
        let padded = [&gif[..], &[0, 0, 0]].concat();
        let out = strip_for_send("bin", padded).expect("padded");
        assert!(out.ends_with(&[0x3B, 0, 0, 0]) && !holds(&out, LOCATION));
        let clean = strip_for_send("gif", gif.clone()).unwrap();
        assert_eq!(strip_for_send("gif", body.to_vec()).unwrap(), clean[..clean.len() - 1]);
    }

    /// A movie of sound alone (any brand) keeps its tags as an M4A does, and
    /// loses only where, when and on what it was recorded; a video under the
    /// same brands is still cleaned (HOL-SEC-283 review, L2).
    #[test]
    fn a_movie_of_sound_keeps_its_tags() {
        for brand in [b"M4A ", b"isom", b"mp42", b"dash", b"qt  "] {
            let song = sound_with_tags(brand, false);
            for name in ["m4a", "aac", "", "bin", "m4b"] {
                assert_eq!(strip_for_send(name, song.clone()), Ok(super::fixtures::undated(&song)), "{brand:?} .{name}");
            }
            // Under a video's name it is cleaned as one, as before.
            assert!(!holds(&strip_for_send("mp4", song.clone()).unwrap(), SONG_TITLE), "{brand:?} .mp4");
            let located = sound_with_tags(brand, true);
            let out = strip_for_send("m4a", located.clone()).expect("cleans");
            assert_eq!(out.len(), located.len());
            assert!(!holds(&out, LOCATION) && !holds(&out, b"PHONE-MODEL"), "{brand:?}: the place and the device go");
            assert!(!holds(&out, b"com.apple.quicktime.location") && !holds(&out, b"\xA9xyz"), "{brand:?}");
            assert_eq!(out.windows(SONG_TITLE.len()).filter(|w| *w == SONG_TITLE).count(), 2, "{brand:?}: both titles stay");
            assert!(holds(&out, b"COVER") && holds(&out, b"AAC-FRAME-BYTES"), "{brand:?}");
            // A video under the same brand is still a video.
            let mut video = mp4_with_location();
            video[8..12].copy_from_slice(brand);
            for name in ["m4a", "bin", "mp4"] {
                assert!(!holds(&strip_for_send(name, video.clone()).expect("cleans"), LOCATION), "{brand:?} video .{name}");
            }
        }
        // A sound movie cut short in its samples keeps its bytes but its
        // times, unless it names a place.
        let cut = |d: Vec<u8>| d[..d.len() - 5].to_vec();
        let song = cut(sound_with_tags(b"M4A ", false));
        assert_eq!(strip_for_send("m4a", song.clone()), Ok(super::fixtures::undated(&song)));
        assert!(strip_for_send("m4a", cut(sound_with_tags(b"M4A ", true))).is_err());
        // A movie whose track overruns still shows its sound handlers, and
        // is refused: its walk cannot see past the track (HOL-SEC-287).
        let mut broken = sound_with_tags(b"isom", false);
        let trak = broken.windows(4).position(|w| w == b"trak").expect("trak") - 4;
        broken[trak..trak + 4].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        assert_eq!(content_of(&broken), Some(Content::Sound));
        assert!(strip_for_send("bin", broken).is_err());
        // A movie holding a sound track beside a GPS track is a video.
        let mut both = mp4_with_location();
        let vide = both.windows(4).position(|w| w == b"vide").expect("vide");
        both[vide..vide + 4].copy_from_slice(b"soun");
        assert!(!holds(&strip_for_send("m4a", both).expect("cleans"), LOCATION));
        // A movie cut before any track shows is refused under every name.
        // Changed in 0.15 (HOL-SEC-287): a sound name sent it whole, though no
        // walked movie proved the rest was samples.
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isommp41");
        let lost = [ftyp, bx(b"mdat", &[0x21; 64])[..40].to_vec()].concat();
        for name in ["m4a", "aac", "m4b", "bin", "", "mp4"] {
            assert!(strip_for_send(name, lost.clone()).is_err(), ".{name}");
        }
        // With a sound brand it is sound under any name but a video's, and
        // refused too.
        let mut lost = lost;
        lost[8..12].copy_from_slice(b"M4A ");
        assert_eq!(content_of(&lost), Some(Content::Sound));
        assert!(strip_for_send("bin", lost).is_err());
        // A place where the walk does not look.
        let mut hidden = sound_with_tags(b"isom", false);
        hidden.extend(bx(b"free", &bx(b"\xA9xyz", LOCATION)));
        assert!(strip_for_send("m4a", hidden).is_err());
        // Real files: ffmpeg's music (isom, mp42, cover art), a QuickTime
        // recording with `©xyz`, a key list naming a location, and a video.
        let d = fixture("sound_mp42_cover.m4a");
        assert!(holds(&d, SONG_TITLE));
        assert_eq!(strip_for_send("m4a", d.clone()).as_deref(), Ok(d.as_slice()));
        // ffmpeg wrote this one's location as a 3GPP `loci` box.
        let d = fixture("sound_isom_cover.m4a");
        let out = strip_for_send("m4a", d.clone()).expect("cleans");
        assert!(holds(&d, b"loci") && !holds(&out, b"loci"));
        let changed = (0..d.len()).filter(|k| d[*k] != out[*k]).count();
        assert!(holds(&out, SONG_TITLE) && changed <= 0x23, "only the location goes ({changed} bytes)");
        for name in ["sound_located_qt.mov", "sound_mdta_keys.m4a"] {
            let d = fixture(name);
            assert!(holds(&d, LOCATION) && holds(&d, SONG_TITLE), "precondition {name}");
            let out = strip_for_send("m4a", d).expect(name);
            assert!(!holds(&out, LOCATION) && holds(&out, SONG_TITLE), "{name}");
        }
        let video = fixture("video_isom_keys.mp4");
        assert!(holds(&video, LOCATION));
        for name in ["m4a", "bin", "mp4"] {
            assert!(!holds(&strip_for_send(name, video.clone()).expect("cleans"), LOCATION), "video .{name}");
        }
    }

    /// A Motion JPEG stream keeps every picture, each cleaned, never cut short;
    /// a later picture cut short leaves as far as its walk cleaned it. A
    /// multi-picture file (MPF) leaves as its first picture (L3).
    #[test]
    fn a_motion_jpeg_keeps_every_picture() {
        let pictures = |d: &[u8]| d.windows(3).filter(|w| *w == [0xFF, 0xD8, 0xFF]).count();
        // A picture with its metadata, without the fixture's trailing block.
        let frame = |o: u16| {
            let j = jpeg_with_gps(o);
            let end = j.windows(4).position(|w| w == [0xFF, 0xD9, 0xFF, 0xD8]).expect("eoi") + 2;
            j[..end].to_vec()
        };
        let stream = [frame(1), frame(6), frame(3)].concat();
        for name in ["mjpeg", "mjpg", "jpg", "bin", ""] {
            let out = strip_for_send(name, stream.clone()).expect(name);
            assert_eq!(pictures(&out), 3, ".{name}");
            assert!(!holds(&out, LOCATION), ".{name}");
            assert_eq!(out, [frame(1), frame(6), frame(3)].map(|p| strip_jpeg(&p).unwrap()).concat());
        }
        // A stream cut inside a later picture's tables leaves that picture
        // cleaned up to the cut. Changed in 0.15 (HOL-SEC-287): the cut
        // picture's raw bytes were refused here for holding Exif.
        let cut = frame(6);
        let cut = &cut[..cut.len() / 2];
        assert!(holds(cut, b"Exif\0"));
        let out = strip_for_send("mjpeg", [frame(1), cut.to_vec()].concat()).expect("a cut stream, cleaned");
        assert!(!holds(&out, LOCATION) && pictures(&out) == 2);
        let clean = strip_jpeg(&frame(1)).unwrap();
        let cut = &clean[..clean.len() / 2];
        assert!(!metadata_left(cut));
        let out = strip_for_send("mjpeg", [frame(1), cut.to_vec()].concat()).expect("a cut stream");
        let first = strip_jpeg(&frame(1)).unwrap();
        assert!(out.starts_with(&first) && out.len() > first.len() + 2 && cut.starts_with(&out[first.len()..]));
        let real = fixture("stream_two_frames.mjpeg");
        let out = strip_for_send("mjpeg", real.clone()).expect("real");
        assert_eq!(pictures(&out), pictures(&real));
        assert!(pictures(&real) > 1);
        // MPF names the pictures after the first; they leave with the index.
        let first = frame(1);
        let mpf = [&first[..2], &[0xFF, 0xE2, 0, 10], b"MPF\0II*\0", &first[2..]].concat();
        let mpo = [mpf, frame(1)].concat();
        let out = strip_for_send("mpo", mpo).unwrap();
        assert_eq!(pictures(&out), 1);
        assert!(!holds(&out, LOCATION));
    }

    /// A Photoshop large document (PSB) is cleaned like a PSD: its 8-byte
    /// layer length read, its file info gone, a linked layer refused (L4).
    #[test]
    fn a_photoshop_large_document_is_cleaned() {
        let resource = |id: u16, body: &[u8]| {
            let pad: &[u8] = if body.len() % 2 == 1 { &[0] } else { &[] };
            [b"8BIM".as_slice(), &id.to_be_bytes(), &[0, 0], &(body.len() as u32).to_be_bytes(), body, pad].concat()
        };
        let psb = |layers: &[u8]| {
            let res = [resource(0x03ED, &[0; 16]), resource(0x0424, XMP_PACKET)].concat();
            [
                b"8BPS\0\x02\0\0\0\0\0\0\0\x03\0\0\0\x10\0\0\0\x10\0\x08\0\x03".as_slice(),
                &[0, 0, 0, 0],
                &(res.len() as u32).to_be_bytes(),
                &res,
                &(layers.len() as u64).to_be_bytes(),
                layers,
                &[0, 0],
                &[0x55; 768],
            ]
            .concat()
        };
        let plain = psb(&[0u8; 12]);
        for name in ["psb", "psd", "bin", ""] {
            let out = strip_for_send(name, plain.clone()).expect(name);
            assert!(!holds(&out, LOCATION) && holds(&out, &[0x55; 768]), ".{name}");
            assert_eq!(out.len(), plain.len() - (12 + XMP_PACKET.len()) - (XMP_PACKET.len() & 1));
        }
        let linked = psb(&[&[0u8; 8][..], b"8B64lnk2", &[0; 8]].concat());
        assert!(strip_for_send("psb", linked).is_err());
        let mut v3 = plain.clone();
        v3[5] = 3;
        assert!(strip_for_send("psb", v3.clone()).is_err(), "an unknown version under its name");
        assert_eq!(strip_for_send("bin", v3.clone()), Ok(v3), "no Photoshop file under another");
        // A layer length past the file refuses it.
        let mut long = plain;
        let at = long.len() - 768 - 2 - 12 - 8;
        long[at..at + 8].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(strip_for_send("psb", long).is_err());
    }

    /// An Insta360 file ends in a trailer of records (GPS among them) after its
    /// last box, which no walk here reads: it is refused under any name, even
    /// laid out as a box (L5; the trailer is built from exiftool's reading).
    #[test]
    fn an_insta360_trailer_refuses_the_file() {
        let gps = [&[0u8; 11][..], LOCATION, &[0; 25]].concat();
        let records = [gps.as_slice(), &[0, 0x07], &(gps.len() as u32).to_le_bytes()].concat();
        let footer = |size: usize| [&[0u8; 32][..], &(size as u32).to_le_bytes(), &[3, 0, 0, 0], INSTA360_TRAILER].concat();
        let trailer = [records.clone(), footer(records.len() + 72)].concat();
        let as_box = bx(b"free", &[records.as_slice(), &footer(records.len() + 80)].concat());
        for tail in [trailer, as_box] {
            let insv = [mp4_with_location(), tail].concat();
            for name in ["insv", "mp4", "bin", ""] {
                assert!(strip_for_send(name, insv.clone()).is_err(), ".{name}");
            }
        }
    }
}

#[cfg(test)]
mod rev3 {
    use super::*;

    const LOCATION: &[u8] = b"+37.7749-122.4194";
    const LOCATION2: &[u8] = b"+48.8584+002.2945";

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }
    fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[version, 0, 0, 0][..], body].concat())
    }
    fn holds(d: &[u8], needle: &[u8]) -> bool {
        d.windows(needle.len()).any(|w| w == needle)
    }
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(secs)).ok()
    }
    /// One track with one sample in its sample tables (the fixtures' `track`).
    fn track(id: u8, handler: &[u8; 4], sample_offset: u32, sample_len: u32) -> Vec<u8> {
        let tkhd = full(b"tkhd", 0, &[&[0u8; 8][..], &[0, 0, 0, id], &[0; 68]].concat());
        let mdhd = full(b"mdhd", 0, &[0u8; 20]);
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], handler, &[0; 12]].concat());
        let stsc = full(b"stsc", 0, &[0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
        let stsz = full(b"stsz", 0, &[&[0u8; 4][..], &[0, 0, 0, 1], &sample_len.to_be_bytes()].concat());
        let stco = full(b"stco", 0, &[&[0, 0, 0, 1][..], &sample_offset.to_be_bytes()].concat());
        let stbl = bx(b"stbl", &[full(b"stsd", 0, &[0, 0, 0, 0]), stsc, stsz, stco].concat());
        bx(b"trak", &[tkhd, bx(b"mdia", &[mdhd, hdlr, bx(b"minf", &stbl)].concat())].concat())
    }

    /// ffmpeg `-movflags frag_keyframe` (no empty_moov): the first fragment is
    /// an ordinary moov + mdat, the rest are moof + mdat. `tfhd_flags` says how
    /// the GPS fragment names its sample size (0x10: in its tfhd).
    fn ffmpeg_frag_keyframe_layout(handler: &[u8; 4], tfhd_flags: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isomiso2");
        let (video, gps1, gps2) = (b"VIDEO-KEYFRAME".to_vec(), [b"GPS ".as_slice(), LOCATION].concat(), [b"GPS ".as_slice(), LOCATION2].concat());
        let size = gps2.len() as u32;
        let trex = |id: u8| full(b"trex", 0, &[&[0, 0, 0, id][..], &[0, 0, 0, 1], &[0; 4], &size.to_be_bytes(), &[0; 4]].concat());
        let moov = |v_at: u32, g_at: u32| bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), track(1, b"vide", v_at, video.len() as u32), track(2, handler, g_at, gps1.len() as u32), bx(b"mvex", &[trex(1), trex(2)].concat())].concat());
        let head = (ftyp.len() + moov(0, 0).len() + 8) as u32;
        let mdat1 = bx(b"mdat", &[video.clone(), gps1.clone()].concat());
        let flagged = |kind: &[u8; 4], flags: u32, body: &[u8]| bx(kind, &[&flags.to_be_bytes()[..], body].concat());
        let tfhd_size = if tfhd_flags & 0x10 != 0 { size.to_be_bytes().to_vec() } else { Vec::new() };
        let moof = |data: u32| bx(b"moof", &[full(b"mfhd", 0, &[0, 0, 0, 2]), bx(b"traf", &[flagged(b"tfhd", tfhd_flags, &[&[0, 0, 0, 2][..], &tfhd_size].concat()), flagged(b"trun", 0x001, &[&1u32.to_be_bytes()[..], &data.to_be_bytes()].concat())].concat())].concat());
        let data = moof(0).len() as u32 + 8;
        [ftyp, moov(head, head + video.len() as u32), mdat1, moof(data), bx(b"mdat", &gps2)].concat()
    }

    pub(super) fn layout_for_test(handler: &[u8; 4], tfhd_flags: u32) -> Vec<u8> {
        ffmpeg_frag_keyframe_layout(handler, tfhd_flags)
    }

    /// HOL-SEC-305 incomplete: in a fragmented file the samples the moov's own
    /// sample tables list (ffmpeg's first fragment) are never zeroed.
    #[test]
    fn rev3_a_fragmented_movie_loses_the_gps_its_moov_lists() {
        for h in [b"meta", b"camm"] {
            let out = strip_for_send("mp4", ffmpeg_frag_keyframe_layout(h, 0x02_0010)).expect("strips");
            assert!(!holds(&out, LOCATION2), "moof run zeroed");
            assert!(!holds(&out, LOCATION), "{}: the first fragment's GPS sample, listed in moov, left with the file", String::from_utf8_lossy(h));
        }
    }

    #[test]
    fn rev3_sanity_without_the_moof_the_gps_goes() {
        // Same file cut before its moof: the moov-listed GPS sample is zeroed.
        let f = ffmpeg_frag_keyframe_layout(b"meta", 0x02_0010);
        let m = f.windows(4).position(|w| w == b"moof").unwrap() - 4;
        let out = strip_for_send("mp4", f[..m].to_vec()).unwrap();
        assert!(!holds(&out, LOCATION));
    }

    /// `tracks` traks, `trex` trex boxes and `trafs` track fragments, none of
    /// them naming each other, plus one timed-metadata track.
    fn mp4_of_many_tracks_and_fragments(tracks: u32, trex: u32, trafs: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"iso5\0\0\0\0iso5");
        let mut moov = full(b"mvhd", 0, &[0; 96]);
        moov.extend(bx(b"trak", &[full(b"tkhd", 0, &[&[0u8; 8][..], &[0, 0, 0, 1]].concat()), bx(b"mdia", &full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat()))].concat()));
        for k in 0..tracks {
            moov.extend(bx(b"trak", &full(b"tkhd", 0, &[&[0u8; 8][..], &(k + 100).to_be_bytes()].concat())));
        }
        let mut mvex = Vec::new();
        for _ in 0..trex {
            mvex.extend(full(b"trex", 0, &[&u32::MAX.to_be_bytes()[..], &[0; 16]].concat()));
        }
        moov.extend(bx(b"mvex", &mvex));
        let mut moof = full(b"mfhd", 0, &[0, 0, 0, 1]);
        for _ in 0..trafs {
            moof.extend(bx(b"traf", &full(b"tfhd", 0, &(u32::MAX - 1).to_be_bytes())));
        }
        [ftyp, bx(b"moov", &moov), bx(b"moof", &moof)].concat()
    }

    /// Same class as HOL-SEC-269: every trex and every traf looks its track up
    /// in a list of every trak, so the cost is tracks x (trex + trafs).
    #[test]
    fn rev3_many_tracks_and_fragments_take_one_pass() {
        // About 3 MiB of each.
        let mp4 = mp4_of_many_tracks_and_fragments(98_304, 98_304, 131_072);
        let len = mp4.len();
        let answer = within(20, move || strip_for_send("mp4", mp4).is_ok());
        assert!(answer.is_some(), "a {len} byte fragmented mp4 was still being stripped after 20 s");
    }

    /// One moof whose timed-metadata fragment has `runs` empty runs.
    fn mp4_of_many_empty_runs(runs: u32) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"iso5\0\0\0\0iso5");
        let trak = bx(b"trak", &[full(b"tkhd", 0, &[&[0u8; 8][..], &[0, 0, 0, 1]].concat()), bx(b"mdia", &full(b"hdlr", 0, &[&[0u8; 4][..], b"meta", &[0; 12]].concat()))].concat());
        let moov = bx(b"moov", &[full(b"mvhd", 0, &[0; 96]), trak].concat());
        let mut traf = full(b"tfhd", 0, &[0, 0, 0, 1, 0, 0, 0, 0]);
        traf[9..12].copy_from_slice(&[0, 0, 0x10]);
        for _ in 0..runs {
            traf.extend(full(b"trun", 0, &0u32.to_be_bytes()));
        }
        let moof = bx(b"moof", &[full(b"mfhd", 0, &[0, 0, 0, 1]), bx(b"traf", &traf)].concat());
        [ftyp, moov, moof].concat()
    }

    /// R-RB-04 says the strip holds about twice a video at most; a moof's runs
    /// are copied, listed and collected before any is zeroed.
    #[test]
    fn rev3_a_moof_of_many_runs_holds_at_most_twice_the_file() {
        let mp4 = mp4_of_many_empty_runs(256 << 10);
        let len = mp4.len();
        let (ok, peak) = within(60, move || crate::test_alloc::peak_during(|| strip_for_send("mp4", mp4).is_ok())).expect("finished");
        assert!(ok, "strips");
        assert!(peak < 2 * len, "held {peak} bytes ({:.1}x) stripping a {len} byte file", peak as f64 / len as f64);
    }
}

#[cfg(test)]
mod rev3_mkv {
    use super::*;
    fn ebml(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &[0x40 | (body.len() >> 8) as u8, body.len() as u8], body].concat()
    }
    /// An MKV whose subtitles need an attached font and whose chapters name
    /// the episode's parts: neither is capture metadata.
    #[test]
    fn rev3_an_mkv_keeps_its_subtitle_fonts_and_chapters() {
        let header = ebml(&[0x1A, 0x45, 0xDF, 0xA3], &ebml(&[0x42, 0x82], b"matroska"));
        let tracks = ebml(&[0x16, 0x54, 0xAE, 0x6B], &ebml(&[0xAE], &ebml(&[0xD7], &[1])));
        let font = ebml(&[0x61, 0xA7], &[ebml(&[0x46, 0x6E], b"Typeset.ttf"), ebml(&[0x46, 0x60], b"font/ttf"), ebml(&[0x46, 0x5C], b"TRUETYPE-FONT-BYTES")].concat());
        let attachments = ebml(&[0x19, 0x41, 0xA4, 0x69], &font);
        let atom = ebml(&[0xB6], &[ebml(&[0x91], &[0]), ebml(&[0x80], &ebml(&[0x85], b"Opening"))].concat());
        let chapters = ebml(&[0x10, 0x43, 0xA7, 0x70], &ebml(&[0x45, 0xB9], &atom));
        let cluster = ebml(&[0x1F, 0x43, 0xB6, 0x75], &[ebml(&[0xE7], &[0]), ebml(&[0xA3], b"\x81\0\0\x80FRAME")].concat());
        let segment = ebml(&[0x18, 0x53, 0x80, 0x67], &[tracks, attachments, chapters, cluster].concat());
        let out = strip_for_send("mkv", [header, segment].concat()).unwrap();
        let has = |n: &[u8]| out.windows(n.len()).any(|w| w == n);
        assert!(has(b"TRUETYPE-FONT-BYTES"), "the subtitle font was voided");
        assert!(has(b"Opening"), "the chapter was voided");
    }
}

// x2-tiff-vault
#[cfg(test)]
pub(crate) mod hol277 {
    use super::fixtures::{jpeg_with_gps, mp4_with_location, png_with_gps, LOCATION};
    use super::*;

    /// A TIFF written for tests: IFDs and picture data appended one after
    /// another, so a parent IFD is written after what it points to.
    pub(crate) struct TiffW {
        pub(crate) le: bool,
        pub(crate) b: Vec<u8>,
    }

    /// An entry's type, count and encoded value.
    pub(crate) type Val = (u16, u32, Vec<u8>);

    impl TiffW {
        pub(crate) fn new(le: bool) -> Self {
            let mut b = if le { b"II\x2A\0".to_vec() } else { b"MM\0\x2A".to_vec() };
            b.extend_from_slice(&[0; 4]);
            TiffW { le, b }
        }

        pub(crate) fn n16(&self, v: u16) -> [u8; 2] {
            if self.le { v.to_le_bytes() } else { v.to_be_bytes() }
        }

        pub(crate) fn n32(&self, v: u32) -> [u8; 4] {
            if self.le { v.to_le_bytes() } else { v.to_be_bytes() }
        }

        pub(crate) fn short(&self, v: &[u16]) -> Val {
            (3, v.len() as u32, v.iter().flat_map(|x| self.n16(*x)).collect())
        }

        pub(crate) fn long(&self, v: &[u32]) -> Val {
            (4, v.len() as u32, v.iter().flat_map(|x| self.n32(*x)).collect())
        }

        pub(crate) fn ascii(s: &[u8]) -> Val {
            (2, s.len() as u32 + 1, [s, b"\0"].concat())
        }

        pub(crate) fn undef(s: &[u8]) -> Val {
            (7, s.len() as u32, s.to_vec())
        }

        fn align(&mut self) {
            if self.b.len() % 2 == 1 {
                self.b.push(0);
            }
        }

        /// Appends picture data; returns where it starts.
        pub(crate) fn data(&mut self, bytes: &[u8]) -> u32 {
            self.align();
            let at = self.b.len() as u32;
            self.b.extend_from_slice(bytes);
            at
        }

        /// Appends an IFD, sorted by tag, and the values its entries cannot
        /// hold; returns its offset and where its next-IFD field is.
        pub(crate) fn ifd(&mut self, mut entries: Vec<(u16, Val)>) -> (u32, usize) {
            entries.sort_by_key(|e| e.0);
            self.align();
            let at = self.b.len();
            let next = at + 2 + 12 * entries.len();
            let mut values = Vec::new();
            let mut table = self.n16(entries.len() as u16).to_vec();
            for (tag, (kind, count, data)) in entries {
                table.extend_from_slice(&self.n16(tag));
                table.extend_from_slice(&self.n16(kind));
                table.extend_from_slice(&self.n32(count));
                if data.len() <= 4 {
                    table.extend_from_slice(&[data.as_slice(), &[0; 4][..4 - data.len()]].concat());
                } else {
                    table.extend_from_slice(&self.n32((next + 4 + values.len()) as u32));
                    values.extend_from_slice(&data);
                    if values.len() % 2 == 1 {
                        values.push(0);
                    }
                }
            }
            table.extend_from_slice(&[0; 4]);
            self.b.extend_from_slice(&table);
            self.b.extend_from_slice(&values);
            (at as u32, next)
        }

        pub(crate) fn set32(&mut self, pos: usize, v: u32) {
            let n = self.n32(v);
            self.b[pos..pos + 4].copy_from_slice(&n);
        }

        pub(crate) fn first(mut self, ifd: u32) -> Vec<u8> {
            self.set32(4, ifd);
            self.b
        }

        /// The entries of a one-strip RGB picture of `w` by 1 pixels at `at`.
        pub(crate) fn picture(&self, w: u16, at: u32) -> Vec<(u16, Val)> {
            vec![
                (0x0100, self.short(&[w])),
                (0x0101, self.short(&[1])),
                (0x0102, self.short(&[8, 8, 8])),
                (0x0103, self.short(&[1])),
                (0x0106, self.short(&[2])),
                (0x0111, self.long(&[at])),
                (0x0115, self.short(&[3])),
                (0x0116, self.short(&[1])),
                (0x0117, self.long(&[3 * w as u32])),
            ]
        }
    }

    /// Everything a camera, an editor or a map tool writes beside a picture.
    pub(crate) const SECRETS: &[&[u8]] = &[LOCATION, b"MAKER", b"MODEL", b"SOFTWARE", b"ARTIST", b"SERIAL123", b"2026:12:04", b"IMG_0001"];

    /// Pixels that must come out unchanged.
    const PIXELS: &[&[u8]] = &[b"PIXEL1", b"PIXEL2", b"RAWRAW", b"ICCPROFILE"];

    /// A two-page TIFF: page one with Exif (and its interoperability IFD),
    /// GPS, XMP, IPTC, Photoshop and GeoTIFF data and a sub-image that points
    /// to its own GPS IFD; page two with a description and a GPS IFD.
    pub(crate) fn tiff_with_everything(le: bool) -> Vec<u8> {
        let mut w = TiffW::new(le);
        let p1 = w.data(b"PIXEL1");
        let p2 = w.data(b"PIXEL2");
        let raw = w.data(b"RAWRAW");
        let gps_entries = || vec![(0x0001, TiffW::ascii(b"N")), (0x001B, TiffW::undef(LOCATION)), (0x0000, (1, 4, vec![2, 3, 0, 0]))];
        let gps = w.ifd(gps_entries()).0;
        let gps2 = w.ifd(gps_entries()).0;
        let gps3 = w.ifd(gps_entries()).0;
        let interop = w.ifd(vec![(0x0001, TiffW::ascii(b"R98"))]).0;
        let exif = w
            .ifd(vec![
                (0x9003, TiffW::ascii(b"2026:12:04 10:00:00")),
                (0xA431, TiffW::ascii(b"SERIAL123")),
                (0xA005, w.long(&[interop])),
                (0x927C, TiffW::undef(&[b"MAKERNOTE".as_slice(), LOCATION].concat())),
            ])
            .0;
        let mut sub = w.picture(2, raw);
        sub.extend([
            (0x00FE, w.long(&[0])),
            (0x828D, w.short(&[2, 2])),
            (0x828E, (1, 4, vec![0, 1, 1, 2])),
            (0x8825, w.long(&[gps3])),
            (0x9C9C, (1, LOCATION.len() as u32, LOCATION.to_vec())),
        ]);
        let sub = w.ifd(sub).0;
        let mut page2 = w.picture(2, p2);
        page2.extend([(0x010E, TiffW::ascii(&[b"Taken at ".as_slice(), LOCATION].concat())), (0x8825, w.long(&[gps2]))]);
        let page2 = w.ifd(page2).0;
        let mut page1 = w.picture(2, p1);
        page1.extend([
            (0x010F, TiffW::ascii(b"MAKER")),
            (0x0110, TiffW::ascii(b"MODEL")),
            (0x0112, w.short(&[6])),
            (0x0131, TiffW::ascii(b"SOFTWARE")),
            (0x0132, TiffW::ascii(b"2026:12:04 10:00:00")),
            (0x013B, TiffW::ascii(b"ARTIST")),
            (0x014A, w.long(&[sub])),
            (0x02BC, TiffW::undef(&[b"<x:xmpmeta>".as_slice(), LOCATION].concat())),
            (0x83BB, TiffW::undef(&[b"\x1c\x02\x5a".as_slice(), LOCATION].concat())),
            (0x8482, (12, 6, [LOCATION, &[0; 31]].concat())),
            (0x8649, TiffW::undef(&[b"8BIM\x04\x04".as_slice(), LOCATION].concat())),
            (0x8769, w.long(&[exif])),
            (0x8773, TiffW::undef(b"ICCPROFILE")),
            (0x8825, w.long(&[gps])),
            (0xC68B, TiffW::ascii(b"IMG_0001.CR2")),
        ]);
        let (page1, next) = w.ifd(page1);
        w.set32(next, page2);
        w.first(page1)
    }

    /// A DNG as a phone or a converter writes it: a preview in IFD0 with the
    /// colour tags, the raw picture in a sub-IFD.
    pub(crate) fn dng_with_gps() -> Vec<u8> {
        let mut w = TiffW::new(true);
        let preview = w.data(b"PIXEL1");
        let raw = w.data(b"RAWRAW");
        let gps = w.ifd(vec![(0x001B, TiffW::undef(LOCATION))]).0;
        let mut raw_ifd = w.picture(2, raw);
        raw_ifd.extend([
            (0x00FE, w.long(&[0])),
            (0x828D, w.short(&[2, 2])),
            (0x828E, (1, 4, vec![0, 1, 1, 2])),
            (0xC61A, w.long(&[64])),
            (0xC61D, w.long(&[1023])),
            (0xC68D, w.long(&[0, 0, 1, 2])),
            (0xC741, TiffW::undef(b"OPCODES-WARP")),
        ]);
        let raw_ifd = w.ifd(raw_ifd).0;
        let mut ifd0 = w.picture(2, preview);
        ifd0.extend([
            (0x00FE, w.long(&[1])),
            (0x010F, TiffW::ascii(b"MAKER")),
            (0x0110, TiffW::ascii(b"MODEL")),
            (0x014A, w.long(&[raw_ifd])),
            (0x8825, w.long(&[gps])),
            (0xC612, (1, 4, vec![1, 6, 0, 0])),
            (0xC614, TiffW::ascii(b"Phone Camera")),
            (0xC621, (10, 9, vec![7; 72])),
            (0xC628, (5, 3, vec![9; 24])),
            (0xC62F, TiffW::ascii(b"SERIAL123")),
            (0xC634, TiffW::undef(&[b"Adobe\0MakN".as_slice(), LOCATION].concat())),
            (0xC65A, w.short(&[21])),
            (0xC68B, TiffW::ascii(b"IMG_0001.DNG")),
            (0xC71B, TiffW::ascii(b"2026:12:04T10:00:00")),
        ]);
        let ifd0 = w.ifd(ifd0).0;
        w.first(ifd0)
    }

    pub(crate) fn holds(d: &[u8], needle: &[u8]) -> bool {
        d.windows(needle.len()).any(|w| w == needle)
    }

    pub(crate) fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let _ = tx.send(f());
            })
            .expect("spawn");
        rx.recv_timeout(std::time::Duration::from_secs(secs)).ok()
    }

    /// The tags of every IFD a cleaned TIFF reaches, in walk order.
    fn tags(d: &[u8]) -> Vec<Vec<u16>> {
        let t = Tiff { d, le: d.starts_with(b"II") };
        let ifds = tiff_ifds(t).expect("a cleaned TIFF walks");
        ifds.keys().map(|&ifd| (0..t.entries(ifd).unwrap()).map(|k| t.entry(ifd, k).unwrap().tag).collect()).collect()
    }

    /// The bytes `vault_upload_file` encrypts for a picked file named `name`:
    /// the user's own file, outside the data root, read through `read_for_send`.
    pub(crate) fn vault_bytes_for(name: &str, picked: &[u8]) -> Result<Vec<u8>, String> {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let path = dir.path().join(name);
        std::fs::write(&path, picked).expect("write picked file");
        read_for_send(&path)
    }

    /// A 2x1 uncompressed RGB TIFF as a camera or a photo export writes it, with
    /// a GPS IFD naming [`LOCATION`].
    pub(crate) fn tiff_photo_with_gps() -> Vec<u8> {
        let mut w = TiffW::new(true);
        let pix = w.data(&[200, 40, 40, 40, 200, 40]);
        let gps = w.ifd(vec![(0x0001, (2, 2, b"N\0".to_vec())), (0x001B, TiffW::undef(LOCATION))]).0;
        let mut ifd0 = w.picture(2, pix);
        ifd0.push((0x8825, w.long(&[gps])));
        let ifd0 = w.ifd(ifd0).0;
        w.first(ifd0)
    }

    /// HOL-SEC-277: a TIFF photo posted to a server channel big enough for the
    /// vault reaches every vault-key holder through `vault_upload_file`.
    #[test]
    fn a_tiff_photo_reaches_the_vault_without_its_location() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/crdt.rs");
        let crdt = std::fs::read_to_string(src).expect("read crdt.rs").replace("\r\n", "\n");
        let start = crdt.find("pub fn vault_upload_file(").expect("vault_upload_file");
        let body = &crdt[start..start + crdt[start..].find("\n}\n").unwrap()];
        assert!(
            body.contains("media_strip::read_for_send(std::path::Path::new(&file_path))"),
            "precondition: the vault encrypts what read_for_send returns for the picked path"
        );
        let tiff = tiff_photo_with_gps();
        assert!(holds(&tiff, LOCATION), "precondition: the photo names where it was taken");
        for name in ["photo.tif", "photo.tiff", "PHOTO.TIF"] {
            let out = vault_bytes_for(name, &tiff).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!holds(&out, LOCATION), "{name}: the vault copy keeps the photo's GPS location");
            assert_eq!(out.len(), tiff.len(), "{name}: nothing moves");
            assert!(holds(&out, &[200, 40, 40, 40, 200, 40]), "{name}: the pixels stay");
        }
    }

    /// The types the post converts to WebP reach the vault as the stripped
    /// original, and a bitmap, which has nowhere to keep a location, unchanged.
    #[test]
    fn converted_photo_types_reach_the_vault_without_their_location() {
        for (name, picked) in [("photo.png", png_with_gps()), ("photo.jpg", jpeg_with_gps(6)), ("photo.jpeg", jpeg_with_gps(1))] {
            assert!(holds(&picked, LOCATION), "precondition: {name} names a location");
            let out = vault_bytes_for(name, &picked).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!holds(&out, LOCATION), "{name}: the vault copy keeps the location");
        }
        let img = image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3]));
        let mut bmp = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut bmp), image::ImageFormat::Bmp).expect("bmp");
        assert_eq!(vault_bytes_for("photo.bmp", &bmp).expect("bmp passes"), bmp, "a plain bitmap passes unchanged");
    }

    /// Every page and sub-image keeps its picture, its layout tags, its
    /// orientation and its colour profile, and loses every other tag and the
    /// bytes they named, in either byte order.
    #[test]
    fn a_tiff_keeps_its_pictures_and_loses_every_other_tag() {
        for le in [true, false] {
            let tiff = tiff_with_everything(le);
            for s in SECRETS.iter().chain(PIXELS) {
                assert!(holds(&tiff, s), "precondition: {}", String::from_utf8_lossy(s));
            }
            let out = strip_for_send("tif", tiff.clone()).expect("a TIFF strips");
            assert_eq!(out.len(), tiff.len(), "nothing moves");
            for s in SECRETS {
                assert!(!holds(&out, s), "le={le}: {} stays", String::from_utf8_lossy(s));
            }
            for s in PIXELS {
                let at = tiff.windows(s.len()).position(|w| w == *s).unwrap();
                assert_eq!(&out[at..at + s.len()], *s, "le={le}: {} moved", String::from_utf8_lossy(s));
            }
            let layout = [0x0100, 0x0101, 0x0102, 0x0103, 0x0106, 0x0111, 0x0115, 0x0116, 0x0117];
            let with = |extra: &[u16]| {
                let mut v = [&layout[..], extra].concat();
                v.sort();
                v
            };
            assert_eq!(
                tags(&out),
                vec![with(&[0x00FE, 0x828D, 0x828E]), with(&[]), with(&[0x0112, 0x014A, 0x8773])],
                "le={le}: the sub-image, page two and page one keep their pictures' tags"
            );
            let t = Tiff { d: &out, le };
            let ifd0 = t.u32(4).unwrap() as usize;
            let orientation = (0..t.entries(ifd0).unwrap()).map(|k| t.entry(ifd0, k).unwrap()).find(|e| e.tag == 0x0112).unwrap();
            assert_eq!(t.u16(orientation.at + 8).unwrap(), 6, "le={le}: the orientation stays");
            assert_eq!(strip_for_send("tiff", out.clone()).unwrap(), out, "le={le}: a cleaned TIFF is clean");
        }
    }

    /// A DNG keeps its raw picture and what colours it, and loses its GPS IFD,
    /// the camera's serial number, maker data, original name and times.
    #[test]
    fn a_dng_keeps_its_raw_picture_and_loses_its_location() {
        let dng = dng_with_gps();
        let out = strip_for_send("DNG", dng.clone()).expect("a DNG strips");
        assert_eq!(out.len(), dng.len());
        for s in SECRETS {
            assert!(!holds(&out, s), "{} stays", String::from_utf8_lossy(s));
        }
        for s in [b"PIXEL1".as_slice(), b"RAWRAW", b"OPCODES-WARP", b"Phone Camera", &[7; 72], &[9; 24]] {
            assert!(holds(&out, s), "{} goes", String::from_utf8_lossy(s));
        }
        let layout = [0x00FE, 0x0100, 0x0101, 0x0102, 0x0103, 0x0106, 0x0111, 0x0115, 0x0116, 0x0117];
        assert_eq!(
            tags(&out),
            vec![
                [&layout[..], &[0x828D, 0x828E, 0xC61A, 0xC61D, 0xC68D, 0xC741]].concat(),
                [&layout[..], &[0x014A, 0xC612, 0xC614, 0xC621, 0xC628, 0xC65A]].concat(),
            ]
        );
    }

    #[test]
    fn tiff_keep_list_is_sorted_and_names_no_metadata() {
        assert!(TIFF_KEEP.windows(2).all(|w| w[0] < w[1]), "binary search needs a sorted list");
        for tag in [0x010E, 0x010F, 0x0110, 0x0131, 0x0132, 0x013B, 0x013C, 0x02BC, 0x8298, 0x83BB, 0x8649, 0x8769, 0x8825, 0xA005, 0x9C9B, 0x9C9C, 0x935C, 0x8482, 0x87AF, 0xC615, 0xC62F, 0xC630, 0xC634, 0xC65D, 0xC68B, 0xC68C, 0xC6F5, 0xC71B, 0xC71D, 0xCD44] {
            assert!(!tiff_keeps(tag), "{tag:#06X} carries metadata");
        }
    }

    /// One small honest TIFF to damage.
    fn small_tiff(extra: impl FnOnce(&mut TiffW) -> Vec<(u16, Val)>) -> Vec<u8> {
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let mut ifd0 = w.picture(2, pix);
        let more = extra(&mut w);
        ifd0.extend(more);
        let ifd0 = w.ifd(ifd0).0;
        w.first(ifd0)
    }

    fn ifd0_of(d: &[u8]) -> usize {
        u32::from_le_bytes(d[4..8].try_into().unwrap()) as usize
    }

    /// Where entry `tag` of the first IFD sits.
    fn entry_at(d: &[u8], tag: u16) -> usize {
        let ifd = ifd0_of(d);
        let n = u16::from_le_bytes([d[ifd], d[ifd + 1]]) as usize;
        (0..n).map(|k| ifd + 2 + 12 * k).find(|&e| u16::from_le_bytes([d[e], d[e + 1]]) == tag).expect("tag")
    }

    fn set(d: &mut [u8], at: usize, v: &[u8]) {
        d[at..at + v.len()].copy_from_slice(v);
    }

    /// Damaged, looping and crafted TIFFs are refused in time, never sent and
    /// never walked without a bound.
    #[test]
    fn a_damaged_or_crafted_tiff_is_refused_in_time() {
        let base = small_tiff(|_| vec![]);
        let ifd = ifd0_of(&base);
        let n = u16::from_le_bytes([base[ifd], base[ifd + 1]]) as usize;
        let next = ifd + 2 + 12 * n;
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        cases.push(("truncated IFD", base[..next].to_vec()));
        let mut c = base.clone();
        set(&mut c, ifd, &200u16.to_le_bytes());
        cases.push(("an IFD count past the end", c));
        let mut c = base.clone();
        set(&mut c, ifd, &u16::MAX.to_le_bytes());
        cases.push(("65535 entries", c));
        let mut c = base.clone();
        set(&mut c, next, &(ifd as u32).to_le_bytes());
        cases.push(("an IFD that names itself next", c));
        let mut c = base.clone();
        set(&mut c, next, &(ifd as u32 + 2).to_le_bytes());
        cases.push(("an IFD inside another", c));
        let mut c = base.clone();
        set(&mut c, 4, &1u32.to_le_bytes());
        cases.push(("an IFD over the header", c));
        let mut c = base.clone();
        set(&mut c, entry_at(&base, 0x0111) + 8, &(base.len() as u32).to_le_bytes());
        cases.push(("a strip past the end", c));
        let mut c = base.clone();
        set(&mut c, entry_at(&base, 0x0117) + 8, &u32::MAX.to_le_bytes());
        cases.push(("a strip length past the end", c));
        let mut c = base.clone();
        set(&mut c, entry_at(&base, 0x0111) + 8, &(ifd as u32).to_le_bytes());
        cases.push(("a strip inside the IFD", c));
        let mut c = base.clone();
        set(&mut c, entry_at(&base, 0x0100) + 2, &99u16.to_le_bytes());
        cases.push(("a kept tag of an unknown type", c));
        let mut c = base.clone();
        set(&mut c, entry_at(&base, 0x0117), &0x0118u16.to_le_bytes());
        cases.push(("strips without lengths", c));
        let mut c = base.clone();
        set(&mut c, 2, &43u16.to_le_bytes());
        cases.push(("a BigTIFF", c));
        let gps_past_end = small_tiff(|w| vec![(0x8825, w.long(&[1 << 30]))]);
        cases.push(("a GPS IFD past the end", gps_past_end));
        // Picture bytes that also read as a GPS IFD.
        let mut w = TiffW::new(true);
        let gps_ifd = [&1u16.to_le_bytes()[..], &[1, 0, 2, 0, 2, 0, 0, 0, b'N', 0, 0, 0], &[0; 4]].concat();
        let pix = w.data(&gps_ifd);
        let mut ifd0 = w.picture(6, pix);
        ifd0.push((0x8825, w.long(&[pix])));
        let ifd0 = w.ifd(ifd0).0;
        cases.push(("a GPS IFD inside the picture", w.first(ifd0)));
        let mut c = small_tiff(|_| vec![(0x02BC, TiffW::undef(b"<x:xmp"))]);
        let xmp = entry_at(&c, 0x02BC);
        set(&mut c, xmp + 8, &8u32.to_le_bytes());
        cases.push(("XMP inside the picture", c));
        cases.push(("old-style JPEG tables", small_tiff(|w| vec![(0x0207, w.long(&[8]))])));
        let mut c = small_tiff(|w| vec![(0x8825, w.long(&[0]))]);
        let gps_entry = entry_at(&c, 0x8825);
        let own = ifd0_of(&c) as u32;
        set(&mut c, gps_entry + 8, &own.to_le_bytes());
        cases.push(("a GPS IFD that is the IFD naming it", c));
        // A chain of more IFDs than any file holds.
        let mut w = TiffW::new(true);
        let mut prev = None;
        for _ in 0..MAX_IFDS + 1 {
            let (at, next) = w.ifd(vec![]);
            if let Some(p) = prev {
                w.set32(p, at);
            } else {
                w.set32(4, at);
            }
            prev = Some(next);
        }
        cases.push(("too many IFDs", w.b));
        // A million sub-IFDs, all the same empty one.
        let mut w = TiffW::new(true);
        let (empty, _) = w.ifd(vec![]);
        let ifd0 = w.ifd(vec![(0x014A, w.long(&vec![empty; 1 << 20]))]).0;
        cases.push(("a million sub-IFDs", w.first(ifd0)));
        // 65536 strips laid over one 256 KiB picture.
        let mut w = TiffW::new(true);
        let pix = w.data(&vec![7; 1 << 18]);
        let mut ifd0 = w.picture(1, pix);
        ifd0.retain(|(tag, _)| *tag != 0x0111 && *tag != 0x0117);
        ifd0.push((0x0111, w.long(&vec![pix; 1 << 16])));
        ifd0.push((0x0117, w.long(&vec![1 << 18; 1 << 16])));
        let ifd0 = w.ifd(ifd0).0;
        cases.push(("strips over each other", w.first(ifd0)));
        // 60,000 removed tags naming one 256 KiB block.
        let mut w = TiffW::new(true);
        let blob = w.data(&vec![7; 1 << 18]);
        let pix = w.data(b"PIXEL1");
        let mut ifd0 = w.picture(2, pix);
        let at = w.n32(blob);
        ifd0.extend((0..60_000).map(|_| (0xFFFF, (7, 1 << 18, at.to_vec()))));
        let ifd0 = w.ifd(ifd0).0;
        cases.push(("removed tags over each other", w.first(ifd0)));
        // The Exif and GPS IFDs at one place.
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let shared = w.ifd(vec![(0x0001, TiffW::ascii(b"N"))]).0;
        let mut ifd0 = w.picture(2, pix);
        ifd0.extend([(0x8769, w.long(&[shared])), (0x8825, w.long(&[shared]))]);
        let ifd0 = w.ifd(ifd0).0;
        cases.push(("two IFDs at one place", w.first(ifd0)));
        let mut c = base.clone();
        let bps = entry_at(&base, 0x0102);
        set(&mut c, bps + 8, &(base.len() as u32 - 2).to_le_bytes());
        cases.push(("a kept value past the end", c));
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let mut ifd0 = w.picture(2, pix);
        ifd0.retain(|(tag, _)| *tag != 0x0117);
        ifd0.push((0x0117, w.long(&[6, 6])));
        let ifd0 = w.ifd(ifd0).0;
        cases.push(("more strip lengths than offsets", w.first(ifd0)));
        for (what, bytes) in cases {
            let answer = within(20, move || strip_for_send("tif", bytes).map(|_| ()));
            assert!(matches!(answer, Some(Err(_))), "{what}: {answer:?}");
        }
    }

    /// The bounds refuse only what an honest file never holds: an IFD of
    /// 60,000 tags and a page of 65,536 strips clean in time.
    #[test]
    fn a_tiff_of_many_tags_and_strips_cleans_in_time() {
        let mut w = TiffW::new(true);
        let pix = w.data(&vec![7; 1 << 16]);
        let mut ifd0 = w.picture(1, pix);
        ifd0.retain(|(tag, _)| *tag != 0x0111 && *tag != 0x0117);
        ifd0.push((0x0111, w.long(&(0..1 << 16).map(|k| pix + k).collect::<Vec<_>>())));
        ifd0.push((0x0117, w.long(&vec![1; 1 << 16])));
        ifd0.extend((0..60_000).map(|_| (0xFFFF, TiffW::undef(LOCATION))));
        let ifd0 = w.ifd(ifd0).0;
        let tiff = w.first(ifd0);
        let out = within(20, move || strip_for_send("tif", tiff)).expect("in time").expect("cleans");
        assert!(!holds(&out, LOCATION));
        assert!(holds(&out, &vec![7; 1 << 16]), "the picture stays");
    }

    /// A file named as a TIFF that is none is refused, as every covered type is.
    #[test]
    fn a_file_named_as_a_covered_type_that_does_not_parse_is_refused() {
        for name in ["x.tif", "x.TIFF", "x.dng", "x.jxl", "x.psd", "x.3gp", "x.3g2"] {
            assert!(strips_on_send(Path::new(name).extension().unwrap().to_str().unwrap()), "{name}");
            assert_eq!(vault_bytes_for(name, b"not a picture at all"), Err(REFUSED.to_string()), "{name}");
        }
    }

    pub(crate) fn jxl_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((8 + body.len()) as u32).to_be_bytes()[..], kind, body].concat()
    }

    /// A JPEG XL in its container keeps its codestream and loses its Exif,
    /// XMP, JUMBF, compressed and JPEG reconstruction boxes.
    #[test]
    fn a_jpeg_xl_loses_its_metadata_boxes() {
        let sig = JXL_SIGNATURE.to_vec();
        let ftyp = jxl_box(b"ftyp", b"jxl \0\0\0\0jxl ");
        let code = jxl_box(b"jxlc", &[0xFF, 0x0A, 1, 2, 3]);
        let exif = jxl_box(b"Exif", &[&[0, 0, 0, 0][..], &super::fixtures::exif_with_gps(1)].concat());
        let xml = jxl_box(b"xml ", LOCATION);
        let brob = jxl_box(b"brob", &[b"Exif".as_slice(), LOCATION].concat());
        let jumb = jxl_box(b"jumb", LOCATION);
        let jbrd = jxl_box(b"jbrd", LOCATION);
        let big = [&1u32.to_be_bytes()[..], b"xml ", &(16 + LOCATION.len() as u64).to_be_bytes(), LOCATION].concat();
        let file = [sig.clone(), ftyp.clone(), exif, xml, code.clone(), brob, jumb, jbrd, big].concat();
        assert_eq!(strip_for_send("jxl", file).unwrap(), [sig.clone(), ftyp.clone(), code.clone()].concat());
        let last = [sig.clone(), ftyp.clone(), [&0u32.to_be_bytes()[..], b"jxlc", &[0xFF, 0x0A]].concat()].concat();
        assert_eq!(strip_for_send("jxl", last.clone()).unwrap(), last, "a last box to the end of the file stays");
        let bare = [0xFF, 0x0A, 9, 9, 9].to_vec();
        assert_eq!(strip_for_send("jxl", bare.clone()).unwrap(), bare, "a bare codestream has nowhere to keep metadata");
        let whole = [sig.clone(), ftyp.clone(), jxl_box(b"xml ", LOCATION)].concat();
        for cut in [whole.len() - 1, sig.len() + 3] {
            assert!(strip_for_send("jxl", whole[..cut].to_vec()).is_err(), "a box cut at {cut}");
        }
        let short = [sig.clone(), ftyp.clone(), [&4u32.to_be_bytes()[..], b"xml "].concat()].concat();
        assert!(strip_for_send("jxl", short).is_err(), "a box shorter than its header");
        let empty = [sig, ftyp, [&1u32.to_be_bytes()[..], b"xml ", &0u64.to_be_bytes()].concat()].concat();
        let answer = within(20, move || strip_for_send("jxl", empty).is_err());
        assert_eq!(answer, Some(true), "a box whose 64-bit size is zero");
    }

    pub(crate) fn psd_resource(id: u16, data: &[u8]) -> Vec<u8> {
        let pad: &[u8] = if data.len() % 2 == 1 { &[0] } else { &[] };
        [b"8BIM".as_slice(), &id.to_be_bytes(), &[0, 0], &(data.len() as u32).to_be_bytes(), data, pad].concat()
    }

    /// A PSD with resolution, Exif, XMP, IPTC and a thumbnail resource, then a
    /// layer section holding `layers`.
    pub(crate) fn psd_with(version: u16, layers: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let header = [b"8BPS".as_slice(), &version.to_be_bytes(), &[0; 6], &3u16.to_be_bytes(), &1u32.to_be_bytes(), &2u32.to_be_bytes(), &8u16.to_be_bytes(), &3u16.to_be_bytes()].concat();
        let modes = 0u32.to_be_bytes();
        let resolution = psd_resource(0x03ED, &[0, 72, 0, 0, 0, 1, 0, 1, 0, 72, 0, 0, 0, 1, 0, 1]);
        let named = [b"8BIM".as_slice(), &0x040Fu16.to_be_bytes(), &[3, b'i', b'c', b'c'], &3u32.to_be_bytes(), b"ICC", &[0]].concat();
        let metadata = [
            psd_resource(0x0422, &super::fixtures::exif_with_gps(1)),
            psd_resource(0x0424, &[b"<x:xmpmeta>".as_slice(), LOCATION].concat()),
            psd_resource(0x0404, &[b"\x1c\x02\x5a".as_slice(), LOCATION].concat()),
            psd_resource(0x040C, b"THUMBNAIL"),
            psd_resource(0x043E, b"/Users/someone/Desktop/IMG_0001.psd"),
        ]
        .concat();
        let resources = [resolution.clone(), metadata, named.clone()].concat();
        let tail = [&(layers.len() as u32).to_be_bytes()[..], layers, &[0, 0], b"PIXEL1"].concat();
        let file = [&header[..], &modes, &(resources.len() as u32).to_be_bytes(), &resources, &tail].concat();
        let kept = [resolution, named].concat();
        let want = [&header[..], &modes, &(kept.len() as u32).to_be_bytes(), &kept, &tail].concat();
        (file, want)
    }

    /// A PSD loses its file info resources and keeps the rest byte for byte; one
    /// whose layers embed or link another file (a smart object), or a PSB, is
    /// refused.
    #[test]
    fn a_photoshop_file_loses_its_file_info() {
        let layers = [&0u32.to_be_bytes()[..], &0u32.to_be_bytes(), b"8BIMluni", &4u32.to_be_bytes(), b"name"].concat();
        let (psd, want) = psd_with(1, &layers);
        assert!(holds(&psd, LOCATION) && holds(&psd, b"IMG_0001"));
        let out = strip_for_send("psd", psd).unwrap();
        assert_eq!(out, want);
        for key in [b"lnk2", b"lnk3", b"lnkD", b"lnkE", b"SoLd", b"SoLE", b"PlLd", b"plLd"] {
            for sig in [b"8BIM", b"8B64"] {
                let linked = [&layers[..], sig, key, &4u32.to_be_bytes(), b"liFD"].concat();
                let (psd, _) = psd_with(1, &linked);
                assert!(strip_for_send("psd", psd).is_err(), "{}", String::from_utf8_lossy(key));
            }
        }
        assert!(strip_for_send("psd", psd_with(2, &layers).0).is_err(), "a PSB");
        let (psd, _) = psd_with(1, &layers);
        for cut in [20, 40, psd.len() - 12] {
            assert!(strip_for_send("psd", psd[..cut].to_vec()).is_err(), "cut at {cut}");
        }
    }

    /// A 3GP or 3G2 video is an ISO base media file: its `udta` (where the
    /// 3GPP `loci` location box lives) and timed metadata go as an MP4's do.
    #[test]
    fn a_3gp_video_loses_its_location() {
        let mp4 = mp4_with_location();
        assert!(holds(&mp4, LOCATION));
        let want = strip_for_send("mp4", mp4.clone()).unwrap();
        for ext in ["3gp", "3G2"] {
            let out = strip_for_send(ext, mp4.clone()).unwrap();
            assert!(!holds(&out, LOCATION), "{ext}");
            assert_eq!(out, want, "{ext}");
        }
    }

    /// A TIFF whose IFD0 holds `entries` copies of pointer tag `tag`, each an
    /// array of `array / 4` zero pointers over one shared block.
    fn tiff_of_zero_pointers(tag: u16, entries: usize, array: usize) -> Vec<u8> {
        let mut w = TiffW::new(true);
        let zeros = w.data(&vec![0; array]);
        let pix = w.data(b"PIXEL1");
        let mut ifd0 = w.picture(2, pix);
        let at = w.n32(zeros).to_vec();
        ifd0.extend((0..entries).map(|_| (tag, (4u16, (array / 4) as u32, at.clone()))));
        let ifd0 = w.ifd(ifd0).0;
        w.first(ifd0)
    }

    /// The IFD walk reads each pointer array against the file's budget: arrays
    /// laid over one block are refused in time, even at the send cap, and
    /// arrays side by side are each read once.
    #[test]
    fn ifd_pointer_arrays_cost_what_the_file_holds() {
        let cases = [
            ("65,000 Exif pointer arrays over one 1 MiB block", tiff_of_zero_pointers(0x8769, 65_000, 1 << 20)),
            ("65,000 sub-IFD arrays over one 1 MiB block", tiff_of_zero_pointers(SUB_IFDS, 65_000, 1 << 20)),
            ("1,000 GPS pointer arrays over one 32 MiB block", tiff_of_zero_pointers(0x8825, 1_000, 32 << 20)),
        ];
        for (what, tiff) in cases {
            let answer = within(20, move || strip_for_send("tif", tiff).map(|_| ()));
            assert!(matches!(answer, Some(Err(_))), "{what}: {answer:?}");
        }
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let mut ifd0 = w.picture(2, pix);
        for _ in 0..32 {
            let zeros = w.data(&vec![0; 1 << 20]);
            ifd0.push((0x8769, (4, 1 << 18, w.n32(zeros).to_vec())));
        }
        let ifd0 = w.ifd(ifd0).0;
        let tiff = w.first(ifd0);
        let answer = within(20, move || strip_for_send("tif", tiff).map(|out| holds(&out, b"PIXEL1")));
        assert_eq!(answer, Some(Ok(true)), "32 MiB of pointer arrays side by side");
    }

    pub(crate) fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        [&[0xFF, marker][..], &((payload.len() + 2) as u16).to_be_bytes(), payload].concat()
    }

    /// A JPEG as a camera embeds it in a TIFF or DNG, with its own Exif, XMP,
    /// comment and Photoshop block naming [`LOCATION`]; and the same JPEG as
    /// it must leave, those payloads zeroed in place.
    pub(crate) fn jpeg_with_its_own_exif() -> (Vec<u8>, Vec<u8>) {
        let jfif = b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0".as_slice();
        let icc = b"ICC_PROFILE\0\x01\x01\0\0\0\x0APROF00".as_slice();
        let dropped = [
            (0xE1, [b"Exif\0\0GPS ".as_slice(), LOCATION].concat()),
            (0xE1, [b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>".as_slice(), LOCATION].concat()),
            (0xFE, [b"Taken at ".as_slice(), LOCATION].concat()),
            (0xED, [b"Photoshop 3.0\0".as_slice(), LOCATION].concat()),
        ];
        let picture = [
            jpeg_segment(0xDB, &[1; 65]),
            jpeg_segment(0xC0, &[8, 0, 1, 0, 2, 1, 1, 0x11, 0]),
            jpeg_segment(0xDA, &[1, 1, 0, 0, 63, 0]),
            vec![1, 2, 3, 0xFF, 0, 4, 0xFF, 0xD9],
        ]
        .concat();
        let head = [vec![0xFF, 0xD8], jpeg_segment(0xE0, jfif)].concat();
        let segments = dropped.iter().map(|(m, p)| jpeg_segment(*m, p)).collect::<Vec<_>>().concat();
        let blank = dropped.iter().map(|(m, p)| jpeg_segment(*m, &vec![0; p.len()])).collect::<Vec<_>>().concat();
        let file = [head.clone(), segments, jpeg_segment(0xE2, icc), picture.clone()].concat();
        let want = [head, blank, jpeg_segment(0xE2, icc), picture].concat();
        (file, want)
    }

    /// JPEG tables as a JPEG-compressed TIFF keeps them, with an Exif segment;
    /// and the tables as they must leave.
    pub(crate) fn jpeg_tables_with_exif() -> (Vec<u8>, Vec<u8>) {
        let exif = [b"Exif\0\0".as_slice(), LOCATION].concat();
        let tables = jpeg_segment(0xDB, &[2; 65]);
        let file = [vec![0xFF, 0xD8], jpeg_segment(0xE1, &exif), tables.clone(), vec![0xFF, 0xD9]].concat();
        let want = [vec![0xFF, 0xD8], jpeg_segment(0xE1, &vec![0; exif.len()]), tables, vec![0xFF, 0xD9]].concat();
        (file, want)
    }

    /// The places a TIFF keeps a JPEG: 0 an Exif-style thumbnail, 1 JPEG strips
    /// (one of them sparse), 2 a DNG's lossy JPEG tiles, 3 JPEG tables, 4 a
    /// preview beside uncompressed pixels, 5 old-style JPEG strips. Returns the
    /// file and where each JPEG sits with what it must become.
    pub(crate) fn tiff_with_jpeg(kind: u8) -> (Vec<u8>, Vec<(usize, Vec<u8>)>) {
        let (jpg, want) = jpeg_with_its_own_exif();
        let n = jpg.len() as u32;
        let mut w = TiffW::new(kind.is_multiple_of(2));
        let pix = w.data(b"PIXEL1");
        let mut placed = Vec::new();
        let ifd0 = match kind {
            0 => {
                let thumb = w.data(&jpg);
                placed.push((thumb as usize, want));
                let ifd1 = w.ifd(vec![(0x0103, w.short(&[6])), (0x0201, w.long(&[thumb])), (0x0202, w.long(&[n]))]).0;
                let (ifd0, next) = w.ifd(w.picture(2, pix));
                w.set32(next, ifd1);
                ifd0
            }
            1 | 5 => {
                let (a, b) = (w.data(&jpg), w.data(&jpg));
                placed.extend([(a as usize, want.clone()), (b as usize, want)]);
                let mut ifd0 = w.picture(2, pix);
                ifd0.retain(|(t, _)| ![0x0103, 0x0111, 0x0117].contains(t));
                let compression = if kind == 1 { 7 } else { 6 };
                ifd0.extend([(0x0103, w.short(&[compression])), (0x0111, w.long(&[a, b, 0])), (0x0117, w.long(&[n, n, 0]))]);
                w.ifd(ifd0).0
            }
            4 => {
                let preview = w.data(&jpg);
                placed.push((preview as usize, want));
                let mut ifd0 = w.picture(2, pix);
                ifd0.extend([(0x0201, w.long(&[preview])), (0x0202, w.long(&[n]))]);
                w.ifd(ifd0).0
            }
            2 => {
                let tile = w.data(&jpg);
                placed.push((tile as usize, want));
                let raw = vec![
                    (0x00FE, w.long(&[0])),
                    (0x0100, w.short(&[16])),
                    (0x0101, w.short(&[16])),
                    (0x0103, w.short(&[34892])),
                    (0x0142, w.short(&[16])),
                    (0x0143, w.short(&[16])),
                    (0x0144, w.long(&[tile])),
                    (0x0145, w.long(&[n])),
                ];
                let raw = w.ifd(raw).0;
                let mut ifd0 = w.picture(2, pix);
                ifd0.push((SUB_IFDS, w.long(&[raw])));
                w.ifd(ifd0).0
            }
            3 => {
                let strip = w.data(&jpg);
                placed.push((strip as usize, want));
                let mut ifd0 = w.picture(2, strip);
                ifd0.retain(|(t, _)| ![0x0103, 0x0117].contains(t));
                ifd0.extend([(0x0103, w.short(&[7])), (0x0117, w.long(&[n])), (0x015B, TiffW::undef(&jpeg_tables_with_exif().0))]);
                w.ifd(ifd0).0
            }
            _ => unreachable!("no such layout"),
        };
        let tiff = w.first(ifd0);
        if kind == 3 {
            let (tables, want) = jpeg_tables_with_exif();
            placed.push((tiff.windows(tables.len()).position(|x| x == tables).unwrap(), want));
        }
        (tiff, placed)
    }

    /// A JPEG a TIFF keeps as picture data loses its own Exif, XMP, comment and
    /// Photoshop payloads in place; markers, lengths, JFIF, ICC and the picture
    /// stay, so nothing moves.
    #[test]
    fn a_jpeg_inside_a_tiff_loses_its_own_metadata() {
        for kind in 0..6 {
            let (tiff, placed) = tiff_with_jpeg(kind);
            assert!(holds(&tiff, LOCATION), "precondition {kind}");
            let ext = if kind == 2 { "dng" } else { "tif" };
            let out = strip_for_send(ext, tiff.clone()).unwrap_or_else(|e| panic!("{kind}: {e}"));
            assert_eq!(out.len(), tiff.len(), "{kind}: nothing moves");
            assert!(!holds(&out, LOCATION), "{kind}: an embedded JPEG keeps its own location");
            for (at, want) in placed {
                assert_eq!(&out[at..at + want.len()], &want[..], "{kind}: the JPEG at {at}");
            }
        }
        // Uncompressed pixels that happen to read as a JPEG are pixels.
        let (jpg, _) = jpeg_with_its_own_exif();
        let mut w = TiffW::new(true);
        let pix = w.data(&jpg);
        let mut ifd0 = w.picture(2, pix);
        ifd0.retain(|(t, _)| *t != 0x0117);
        ifd0.push((0x0117, w.long(&[jpg.len() as u32])));
        let ifd0 = w.ifd(ifd0).0;
        let out = strip_for_send("tif", w.first(ifd0)).unwrap();
        assert_eq!(&out[pix as usize..pix as usize + jpg.len()], &jpg[..]);
    }

    /// An embedded JPEG this cannot walk to its scan is refused, never sent
    /// with its metadata; damage never panics.
    #[test]
    fn a_jpeg_inside_a_tiff_that_cannot_be_walked_is_refused() {
        let (tiff, placed) = tiff_with_jpeg(1);
        let at = placed[0].0;
        let t = Tiff { d: &tiff, le: tiff.starts_with(b"II") };
        let n32 = |v: u32| if t.le { v.to_le_bytes() } else { v.to_be_bytes() };
        let ifd = t.u32(4).unwrap() as usize;
        let e = (0..t.entries(ifd).unwrap()).map(|k| t.entry(ifd, k).unwrap()).find(|e| e.tag == 0x0117).unwrap();
        let Value::At(lengths) = t.value(&e).unwrap() else { panic!("three lengths sit apart") };
        let lengths = lengths.start;
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        let mut c = tiff.clone();
        c[at + 1] = 0xD9;
        cases.push(("a JPEG strip that does not start as one", c));
        let mut c = tiff.clone();
        set(&mut c, lengths, &n32(30));
        cases.push(("a JPEG strip cut inside its Exif", c));
        let mut c = tiff.clone();
        set(&mut c, lengths, &n32(20));
        cases.push(("a JPEG strip cut before its scan", c));
        let mut c = tiff.clone();
        c[at + 20] = 0x00;
        cases.push(("a JPEG strip with no marker where one belongs", c));
        let mut c = tiff.clone();
        set(&mut c, at + 22, &0xFFFFu16.to_be_bytes());
        cases.push(("a JPEG segment longer than its strip", c));
        let mut c = tiff.clone();
        set(&mut c, at + 22, &1u16.to_be_bytes());
        cases.push(("a JPEG segment shorter than its length field", c));
        let header = [vec![0xFF, 0xD8], jpeg_segment(0xE1, &vec![7; 60_000]), jpeg_segment(0xDA, &[1, 1, 0, 0, 63, 0]), vec![0xFF, 0xD9]].concat();
        let mut w = TiffW::new(true);
        let one = w.data(&header);
        let mut ifd0 = w.picture(2, one);
        ifd0.retain(|(t, _)| ![0x0103, 0x0111, 0x0117].contains(t));
        let n = header.len() as u32;
        ifd0.extend([(0x0103, w.short(&[7])), (0x0111, w.long(&[one, one])), (0x0117, w.long(&[n, n]))]);
        let ifd0 = w.ifd(ifd0).0;
        cases.push(("two JPEG strips over one JPEG that is all header", w.first(ifd0)));
        let (mut c, placed) = tiff_with_jpeg(3);
        c[placed[1].0] = 0;
        cases.push(("JPEG tables that do not start as JPEG", c));
        for (what, bytes) in cases {
            let answer = within(20, move || strip_for_send("tif", bytes).map(|_| ()));
            assert!(matches!(answer, Some(Err(_))), "{what}: {answer:?}");
        }
        for k in 0..tiff.len() {
            for v in [0u8, 0xD8, 0xDA, 0xFF, tiff[k] ^ 0x80] {
                let mut d = tiff.clone();
                d[k] = v;
                assert!(std::panic::catch_unwind(move || strip_tiff(&mut d)).is_ok(), "panic at {k}={v}");
            }
            let mut d = tiff[..k].to_vec();
            assert!(std::panic::catch_unwind(move || strip_tiff(&mut d)).is_ok(), "panic cut at {k}");
        }
    }

    /// Only a .jxl may be a bare JPEG XL codestream; another photo starting
    /// with its two bytes is refused, as before HOL-SEC-277.
    #[test]
    fn a_bare_jpeg_xl_codestream_passes_only_as_a_jxl() {
        let bare = vec![0xFF, 0x0A, 9, 9, 9];
        assert_eq!(strip_for_send("JXL", bare.clone()), Ok(bare.clone()));
        for ext in ["jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "heif", "avif", "tif", "tiff", "dng", "psd"] {
            assert!(strip_for_send(ext, bare.clone()).is_err(), "{ext}");
        }
    }
}

#[cfg(test)]
pub(crate) mod hol278 {
    //! HOL-SEC-278: camera raw files other than DNG.
    use super::fixtures::{bx, LOCATION};
    use super::hol277::{holds, jpeg_tables_with_exif, jpeg_with_its_own_exif, vault_bytes_for, within, TiffW, Val};
    use super::*;

    const CANON_NOTE: &[u8] = b"\x02\0CANON-COLOR-DATA-WHITE-BALANCE";
    const SONY_NOTE: &[u8] = b"SONY-WB-BLACK-LEVELS-ENCRYPTED-9400";
    /// What a Nikon maker note records about a place: LocationInfo and the
    /// barometer's altitude.
    const NIKON_PLACE: &[u8] = b"0100\x01USA\0\x01+37.7749-122.4194";
    const NIKON_ALTITUDE: &[u8] = b"BAROMETER-ALTITUDE-0123m";

    /// A Nikon maker note: its own TIFF after a ten-byte header, with white
    /// balance levels and, with `place`, a LocationInfo naming [`LOCATION`].
    pub(crate) fn nikon_note(le: bool, place: bool) -> Vec<u8> {
        let mut w = TiffW::new(le);
        let mut e: Vec<(u16, Val)> = vec![(0x0001, TiffW::undef(b"0211")), (0x000C, (5, 4, b"WB-LEVELS-RED-BLUE-GREEN-NIKON!!".to_vec()))];
        if place {
            e.push((0x0039, TiffW::undef(NIKON_PLACE)));
            e.push((0x00C3, TiffW::undef(NIKON_ALTITUDE)));
        }
        let ifd = w.ifd(e).0;
        [b"Nikon\0\x02\x11\0\0".as_slice(), &w.first(ifd)].concat()
    }

    /// A TIFF-based raw laid out as cameras write one: a small picture in
    /// IFD0, sub-IFDs with a JPEG preview (with its own Exif, and JPEG tables
    /// with theirs) and the raw picture, a JPEG-compressed thumbnail strip in
    /// IFD1, an Exif IFD holding `note`, and a GPS IFD, XMP, IPTC, GeoTIFF and
    /// free text naming [`LOCATION`].
    pub(crate) fn raw_with_location(le: bool, make: &[u8], note: &[u8]) -> Vec<u8> {
        let (jpg, _) = jpeg_with_its_own_exif();
        let n = jpg.len() as u32;
        let mut w = TiffW::new(le);
        let pix = w.data(b"PIXEL1");
        let raw = w.data(b"RAWRAW");
        let preview = w.data(&jpg);
        let thumb = w.data(&jpg);
        let gps = w.ifd(vec![(0x0000, (1, 4, vec![2, 3, 0, 0])), (0x0001, TiffW::ascii(b"N")), (0x001B, TiffW::undef(LOCATION))]).0;
        let interop = w.ifd(vec![(0x0001, TiffW::ascii(b"R98"))]).0;
        let exif = w
            .ifd(vec![
                (0x9003, TiffW::ascii(b"2026:12:04 10:00:00")),
                (0xA005, w.long(&[interop])),
                (0xA431, TiffW::ascii(b"SERIAL123")),
                (0x927C, TiffW::undef(note)),
                (0x9286, TiffW::undef(&[b"ASCII\0\0\0".as_slice(), LOCATION].concat())),
            ])
            .0;
        let mut raw_ifd = w.picture(2, raw);
        raw_ifd.push((0x00FE, w.long(&[0])));
        let raw_ifd = w.ifd(raw_ifd).0;
        let preview_ifd = w
            .ifd(vec![
                (0x00FE, w.long(&[1])),
                (0x0103, w.short(&[6])),
                (0x015B, TiffW::undef(&jpeg_tables_with_exif().0)),
                (0x0201, w.long(&[preview])),
                (0x0202, w.long(&[n])),
            ])
            .0;
        let thumb_ifd = w.ifd(vec![(0x0103, w.short(&[6])), (0x0111, w.long(&[thumb])), (0x0117, w.long(&[n]))]).0;
        let mut ifd0 = w.picture(2, pix);
        ifd0.extend([
            (0x010E, TiffW::ascii(&[b"Taken at ".as_slice(), LOCATION].concat())),
            (0x010F, TiffW::ascii(make)),
            (0x0110, TiffW::ascii(b"MODEL")),
            (0x014A, w.long(&[preview_ifd, raw_ifd])),
            (0x02BC, TiffW::undef(&[b"<?xpacket begin?><x:xmpmeta>".as_slice(), LOCATION].concat())),
            (0x83BB, TiffW::undef(&[b"\x1c\x02\x5a".as_slice(), LOCATION].concat())),
            (0x8482, (12, 6, [LOCATION, &[0; 31]].concat())),
            (0x8769, w.long(&[exif])),
            (0x8825, w.long(&[gps])),
            (0x9C9C, (1, LOCATION.len() as u32, LOCATION.to_vec())),
        ]);
        let (ifd0, next) = w.ifd(ifd0);
        w.set32(next, thumb_ifd);
        w.first(ifd0)
    }

    /// A Samsung maker note: an IFD at its start in the file's byte order,
    /// naming a place with `place`.
    pub(crate) fn samsung_note(le: bool, place: bool) -> Vec<u8> {
        let w = TiffW::new(le);
        let mut e: Vec<(u16, u16, u32, [u8; 4])> = vec![(0x0001, 7, 4, *b"0100"), (0x0021, 4, 1, w.n32(7))];
        if place {
            e.push((0x0031, 2, 4, *b"Rom\0"));
        }
        let mut note = w.n16(e.len() as u16).to_vec();
        for (tag, kind, count, value) in e {
            note.extend([&w.n16(tag)[..], &w.n16(kind), &w.n32(count), &value].concat());
        }
        note.extend([&[0; 4][..], b"SAMSUNG-WB-DATA"].concat());
        note
    }

    /// What an Olympus maker note's camera settings record from the
    /// manometer: the pressure (in its entry) and the altitude or depth.
    const OLYMPUS_PRESSURE: &[u8] = b"PRES";
    const OLYMPUS_ALTITUDE: &[u8] = b"ALT-123m";
    /// An old-style Olympus maker note, kept whole.
    const OLYMPUS_OLD_NOTE: &[u8] = b"OLYMP\0\x01\0OLD-OLYMPUS-WB-LEVELS";

    /// An Olympus maker note as the manometer cameras write it: "OLYMPUS\0"
    /// (or, with `om`, "OM SYSTEM\0") and a byte order, then an IFD whose
    /// offsets count from the note's start, its camera settings holding the
    /// manometer and its image processing the white balance.
    pub(crate) fn olympus_note(le: bool, om: bool) -> Vec<u8> {
        let head: &[u8] = match (om, le) {
            (false, true) => b"OLYMPUS\0II\x03\0",
            (false, false) => b"OLYMPUS\0MM\0\x03",
            (true, true) => b"OM SYSTEM\0\0\0II\x04\0",
            (true, false) => b"OM SYSTEM\0\0\0MM\0\x04",
        };
        let mut w = TiffW::new(le);
        w.b.resize(head.len(), 0);
        let main = w.ifd(vec![(0x0000, TiffW::undef(b"0100")), (0x2020, (13, 1, vec![0; 4])), (0x2040, (13, 1, vec![0; 4]))]).0 as usize;
        let settings = w
            .ifd(vec![
                (0x0100, w.long(&[1])),
                (0x0900, (3, 2, OLYMPUS_PRESSURE.to_vec())),
                (0x0901, (9, 2, OLYMPUS_ALTITUDE.to_vec())),
                (0x0908, TiffW::ascii(b"2026:12:04 09:00:00")),
            ])
            .0;
        let processing = w.ifd(vec![(0x0100, (3, 4, b"OLYWBLVL".to_vec()))]).0;
        w.set32(main + 2 + 12 + 8, settings);
        w.set32(main + 2 + 24 + 8, processing);
        let mut note = w.b;
        note[..head.len()].copy_from_slice(head);
        note
    }

    /// An Olympus raw: a TIFF whose magic says ORF.
    pub(crate) fn orf(le: bool) -> Vec<u8> {
        orf_with(le, &olympus_note(le, false))
    }

    fn orf_with(le: bool, note: &[u8]) -> Vec<u8> {
        let mut d = raw_with_location(le, b"OLYMPUS IMAGING CORP.", note);
        d[2..4].copy_from_slice(if le { b"RO" } else { b"OR" });
        d
    }

    /// Every TIFF-based raw the clean vouches for: (extension, file, maker note).
    pub(crate) fn cameras() -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
        let mut v = vec![
            ("orf", orf(true), olympus_note(true, false)),
            ("ori", orf(false), olympus_note(false, false)),
            ("orf", orf_with(true, &olympus_note(true, true)), olympus_note(true, true)),
            ("orf", orf_with(false, &olympus_note(false, true)), olympus_note(false, true)),
            ("orf", orf_with(true, OLYMPUS_OLD_NOTE), OLYMPUS_OLD_NOTE.to_vec()),
        ];
        for (ext, le, make, note) in [
            ("nef", true, b"NIKON CORPORATION".as_slice(), nikon_note(true, true)),
            ("nef", false, b"NIKON CORPORATION", nikon_note(false, false)),
            ("nrw", true, b"NIKON", nikon_note(true, true)),
            ("cr2", true, b"Canon", CANON_NOTE.to_vec()),
            ("cr2", false, b"Canon", CANON_NOTE.to_vec()),
            ("arw", true, b"SONY", SONY_NOTE.to_vec()),
            ("sr2", true, b"SONY", SONY_NOTE.to_vec()),
            ("srf", false, b"SONY", SONY_NOTE.to_vec()),
            ("pef", false, b"PENTAX Corporation", b"AOC\0MMPENTAX-WB-LEVELS".to_vec()),
            ("pef", true, b"RICOH IMAGING COMPANY, LTD.", b"PENTAX \0IIPENTAX-WB-LEVELS".to_vec()),
            ("srw", false, b"SAMSUNG", samsung_note(false, false)),
            ("srw", true, b"SAMSUNG", samsung_note(true, false)),
            ("arq", true, b"SONY", SONY_NOTE.to_vec()),
        ] {
            v.push((ext, raw_with_location(le, make, &note), note));
        }
        v
    }

    fn at(d: &[u8], needle: &[u8]) -> usize {
        d.windows(needle.len()).position(|w| w == needle).expect("present")
    }

    /// The raw formats a camera writes reach the vault without their location.
    #[test]
    fn a_camera_raw_reaches_the_vault_without_its_location() {
        for (ext, raw, _) in cameras() {
            assert!(holds(&raw, LOCATION), "precondition: {ext}");
            for name in [format!("photo.{ext}"), format!("PHOTO.{}", ext.to_uppercase())] {
                let out = vault_bytes_for(&name, &raw).unwrap_or_else(|e| panic!("{name}: {e}"));
                assert!(!holds(&out, LOCATION), "{name}: the vault copy keeps the raw's location");
                assert_eq!(out.len(), raw.len(), "{name}: nothing moves");
            }
        }
    }

    /// A raw keeps everything its rendering needs: the maker note, the raw
    /// picture and the camera's own tags stay byte for byte, a Nikon maker
    /// note losing only its LocationInfo. The GPS IFD stays as an empty one,
    /// and the JPEGs inside lose their own Exif.
    #[test]
    fn a_cleaned_raw_keeps_its_maker_note_and_pictures() {
        let (_, jpeg_want) = jpeg_with_its_own_exif();
        for (ext, raw, note) in cameras() {
            let out = strip_for_send(ext, raw.clone()).unwrap_or_else(|e| panic!("{ext}: {e}"));
            assert_eq!(out.len(), raw.len());
            for s in [b"PIXEL1".as_slice(), b"RAWRAW", b"MODEL", b"R98"] {
                let k = at(&raw, s);
                assert_eq!(&out[k..k + s.len()], s, "{ext}: {} changed", String::from_utf8_lossy(s));
            }
            for s in [b"SERIAL123".as_slice(), b"2026:12:04 10:00:00"] {
                let k = at(&raw, s);
                assert!(out[k..k + s.len()].iter().all(|b| *b == 0), "{ext}: {} stays", String::from_utf8_lossy(s));
            }
            let k = at(&raw, &note);
            let mut want = note.clone();
            for place in [NIKON_PLACE, NIKON_ALTITUDE, OLYMPUS_PRESSURE, OLYMPUS_ALTITUDE] {
                if let Some(p) = want.windows(place.len()).position(|w| w == place) {
                    want[p..p + place.len()].fill(0);
                }
            }
            assert_eq!(out[k..k + note.len()], want[..], "{ext}: the maker note changed");
            let (jpg, _) = jpeg_with_its_own_exif();
            let first = at(&raw, &jpg);
            let second = first + jpg.len() + jpg.len() % 2;
            for p in [first, second] {
                assert_eq!(out[p..p + jpg.len()], jpeg_want[..], "{ext}: a JPEG inside keeps its own Exif");
            }
            let (tables, tables_want) = jpeg_tables_with_exif();
            let k = at(&raw, &tables);
            assert_eq!(out[k..k + tables.len()], tables_want[..], "{ext}: JPEG tables keep their own Exif");
            let t = Tiff { d: &out, le: out.starts_with(b"II") };
            let ifd0 = t.u32(4).unwrap() as usize;
            let tags: Vec<u16> = (0..t.entries(ifd0).unwrap()).map(|k| t.entry(ifd0, k).unwrap().tag).collect();
            assert!(tags.contains(&0x8825) && tags.contains(&0x010F), "{ext}: the tables keep their entries");
            let gps = (0..t.entries(ifd0).unwrap()).map(|k| t.entry(ifd0, k).unwrap()).find(|e| e.tag == 0x8825).unwrap();
            let gps = t.u32(gps.at + 8).unwrap() as usize;
            assert_eq!(t.entries(gps).unwrap(), 0, "{ext}: the GPS IFD is left empty");
            assert_eq!(strip_for_send(ext, out.clone()).unwrap(), out, "{ext}: a cleaned raw is clean");
        }
    }

    /// Raw formats without a clean this can vouch for are refused, whatever
    /// their bytes; a `.raw` that is no camera file keeps its bytes.
    #[test]
    fn camera_raw_formats_without_a_cleaner_are_refused() {
        let tiff_raw = raw_with_location(true, b"MAKER", b"OPAQUE-MAKER-NOTE");
        for ext in ["3fr", "dcr", "kdc", "erf", "mos", "mef", "fff", "iiq", "mdc", "raf", "rw2", "x3f"] {
            assert!(strips_on_send(ext), "{ext}");
            assert_eq!(vault_bytes_for(&format!("photo.{ext}"), &tiff_raw), Err(REFUSED.to_string()), "{ext}");
        }
        let magic: &[(&str, &[u8])] = &[
            ("orf", b"IIRO\x08\0\0\0"),
            ("ORF", b"MMOR\0\0\0\x08"),
            ("rw2", b"IIU\0\x18\0\0\0"),
            ("rwl", b"IIU\0\x18\0\0\0"),
            ("raf", b"FUJIFILMCCD-RAW 0201"),
            ("x3f", b"FOVb\0\0\x02\0"),
            ("mrw", b"\0MRM\0\0\0\x10"),
            ("crw", b"II\x1a\0\0\0HEAPCCDR"),
            ("raw", b"IIU\0\x18\0\0\0"),
            ("raw", b"II*\0\x08\0\0\0"),
        ];
        for (ext, head) in magic {
            let file = [head, LOCATION].concat();
            assert!(strips_on_send(ext), "{ext}");
            assert_eq!(vault_bytes_for(&format!("photo.{ext}"), &file), Err(REFUSED.to_string()), "{ext}");
        }
        let dump = b"a raw byte dump that is not a camera file".to_vec();
        assert_eq!(vault_bytes_for("dump.raw", &dump), Ok(dump), "a .raw that is no picture keeps its bytes");
    }

    /// A raw whose maker note is not the one its format's maker writes, or
    /// whose Nikon maker note cannot be read, is refused.
    #[test]
    fn a_raw_whose_maker_note_cannot_be_vouched_for_is_refused() {
        let nikon = |le: bool, note: &[u8]| raw_with_location(le, b"NIKON CORPORATION", note);
        let mut cut = nikon_note(true, true);
        cut.truncate(cut.len() - 4);
        let mut old = nikon_note(true, true);
        old[6] = 1;
        let cases: Vec<(&str, &str, Vec<u8>)> = vec![
            ("a Nikon raw with another maker's note", "nef", nikon(true, SONY_NOTE)),
            ("an old-style Nikon note", "nef", nikon(true, &old)),
            ("a Nikon note cut inside its location", "nef", nikon(true, &cut)),
            ("a Nikon note whose TIFF is none", "nef", nikon(true, b"Nikon\0\x02\x11\0\0XX*\0\x08\0\0\0\0\0")),
            ("a Canon raw made by another maker", "cr2", raw_with_location(true, b"NIKON CORPORATION", &nikon_note(true, true))),
            ("a Sony raw made by another maker", "arw", raw_with_location(true, b"Canon", CANON_NOTE)),
            ("a maker note without a make", "cr2", raw_with_location(true, b"", CANON_NOTE)),
            ("a Samsung note naming a place", "srw", raw_with_location(false, b"SAMSUNG", &samsung_note(false, true))),
            ("a Samsung note past its end", "srw", raw_with_location(true, b"SAMSUNG", &samsung_note(true, false)[..20])),
            ("a Samsung raw made by another maker", "srw", raw_with_location(true, b"Canon", &samsung_note(true, false))),
            ("a Pentax raw with another maker's note", "pef", raw_with_location(true, b"PENTAX", SONY_NOTE)),
            ("an Olympus raw with another maker's note", "orf", {
                let mut d = raw_with_location(true, b"OLYMPUS", CANON_NOTE);
                d[2..4].copy_from_slice(b"RO");
                d
            }),
            ("an ORF magic on a Nikon raw", "nef", {
                let mut d = raw_with_location(true, b"NIKON CORPORATION", &nikon_note(true, true));
                d[2..4].copy_from_slice(b"RO");
                d
            }),
        ];
        for (what, ext, file) in cases {
            assert!(strip_for_send(ext, file).is_err(), "{what}");
        }
    }

    /// Metadata the clean does not know where to find (an Exif block or an XMP
    /// packet inside a maker note or a private tag) refuses the raw.
    #[test]
    fn metadata_the_raw_clean_does_not_know_refuses_the_file() {
        let (jpg, _) = jpeg_with_its_own_exif();
        let note = [CANON_NOTE, &jpg].concat();
        assert!(strip_for_send("cr2", raw_with_location(true, b"Canon", &note)).is_err(), "a preview inside the maker note");
        let note = [SONY_NOTE, b"<x:xmpmeta>".as_slice(), LOCATION].concat();
        assert!(strip_for_send("arw", raw_with_location(true, b"SONY", &note)).is_err(), "an XMP packet inside the maker note");
        let exif = super::hol277::jpeg_segment(0xE1, &[b"Exif\0\0".as_slice(), LOCATION].concat());
        let note = [CANON_NOTE, &[0xFF, 0xD8], &exif].concat();
        assert!(strip_for_send("cr2", raw_with_location(true, b"Canon", &note)).is_err(), "an Exif block inside the maker note");
    }

    /// A small raw made by Canon whose IFD0 also holds `ifd0_extra`.
    fn raw_of(ifd0_extra: impl FnOnce(&mut TiffW) -> Vec<(u16, Val)>) -> Vec<u8> {
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let mut ifd0 = w.picture(2, pix);
        ifd0.push((0x010F, TiffW::ascii(b"Canon")));
        let more = ifd0_extra(&mut w);
        ifd0.extend(more);
        let ifd0 = w.ifd(ifd0).0;
        w.first(ifd0)
    }

    /// Damaged, looping and crafted raws are refused in time and never panic.
    #[test]
    fn a_damaged_or_crafted_raw_is_refused_in_time() {
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        cases.push(("a GPS IFD past the end", raw_of(|w| vec![(0x8825, w.long(&[1 << 30]))])));
        cases.push(("a GPS IFD over the picture", raw_of(|w| vec![(0x8825, w.long(&[8]))])));
        let mut c = raw_of(|w| vec![(0x8825, w.long(&[8]))]);
        let ifd0 = u32::from_le_bytes(c[4..8].try_into().unwrap()) as usize;
        let gps_entry = (0..13).map(|k| ifd0 + 2 + 12 * k).find(|&e| c[e..e + 2] == [0x25, 0x88]).unwrap();
        c[gps_entry + 8..gps_entry + 12].copy_from_slice(&(ifd0 as u32).to_le_bytes());
        cases.push(("a GPS IFD that names its parent", c));
        cases.push(("an XMP value past the end", raw_of(|_| vec![(0x02BC, (7, u32::MAX / 2, vec![0; 8]))])));
        cases.push(("a place tag of an unknown type", raw_of(|_| vec![(0x02BC, (99, 400, vec![0; 4]))])));
        cases.push(("65535 GPS entries", {
            let mut d = raw_of(|w| {
                let gps = w.ifd(vec![(0x001B, TiffW::undef(LOCATION))]).0;
                vec![(0x8825, w.long(&[gps]))]
            });
            let at = at(&d, LOCATION) - 18;
            d[at..at + 2].copy_from_slice(&u16::MAX.to_le_bytes());
            d
        }));
        cases.push(("GPS pointer arrays over one 8 MiB block", {
            let mut w = TiffW::new(true);
            let zeros = w.data(&vec![0; 8 << 20]);
            let pix = w.data(b"PIXEL1");
            let mut ifd0 = w.picture(2, pix);
            ifd0.extend((0..4_000).map(|_| (0x8825, (4u16, (2 << 20) as u32, w.n32(zeros).to_vec()))));
            let ifd0 = w.ifd(ifd0).0;
            w.first(ifd0)
        }));
        cases.push(("a 4,097-IFD chain", {
            let mut w = TiffW::new(true);
            let mut next = 0;
            for _ in 0..4_097 {
                let (ifd, at) = w.ifd(vec![(0x00FE, w.long(&[1]))]);
                w.set32(at, next);
                next = ifd;
            }
            w.first(next)
        }));
        cases.push(("a JPEG preview past the end", raw_of(|w| vec![(0x0201, w.long(&[8])), (0x0202, w.long(&[u32::MAX]))])));
        cases.push(("a JPEG preview without its length", raw_of(|w| vec![(0x0201, w.long(&[8]))])));
        cases.push(("JPEG previews and lengths that differ in number", {
            let (jpg, _) = jpeg_with_its_own_exif();
            raw_of(|w| {
                let one = w.data(&jpg);
                vec![(0x0201, w.long(&[one, one])), (0x0202, w.long(&[jpg.len() as u32]))]
            })
        }));
        cases.push(("4,000 XMP values over one 8 MiB block", {
            let mut w = TiffW::new(true);
            let block = w.data(&vec![0; 8 << 20]);
            let pix = w.data(b"PIXEL1");
            let mut ifd0 = w.picture(2, pix);
            ifd0.extend((0..4_000).map(|_| (0x02BC, (7u16, 8u32 << 20, w.n32(block).to_vec()))));
            let ifd0 = w.ifd(ifd0).0;
            w.first(ifd0)
        }));
        cases.push(("1,000 pages of empty JPEG strips over one 8 MiB table", {
            let mut w = TiffW::new(true);
            let table = w.data(&vec![0; 8 << 20]);
            let pages: Vec<u32> = (0..1_000)
                .map(|_| {
                    let at = w.n32(table).to_vec();
                    w.ifd(vec![(0x0103, w.short(&[6])), (0x0111, (4, 2 << 20, at.clone())), (0x0117, (4, 2 << 20, at))]).0
                })
                .collect();
            let pix = w.data(b"PIXEL1");
            let mut ifd0 = w.picture(2, pix);
            ifd0.push((0x014A, w.long(&pages)));
            let ifd0 = w.ifd(ifd0).0;
            w.first(ifd0)
        }));
        cases.push(("10,000 JPEG previews over one all-header JPEG", {
            let jpeg = [vec![0xFF, 0xD8], super::hol277::jpeg_segment(0xE1, &vec![7; 60_000]), super::hol277::jpeg_segment(0xDA, &[0; 6])].concat();
            raw_of(|w| {
                let one = w.data(&jpeg);
                vec![(0x0201, w.long(&vec![one; 10_000])), (0x0202, w.long(&vec![jpeg.len() as u32; 10_000]))]
            })
        }));
        cases.push(("maker notes over one Nikon note of 60,000 entries", {
            let mut w = TiffW::new(true);
            let big = w.ifd((0..60_000).map(|_| (0x0001, TiffW::undef(b"0211"))).collect()).0;
            let inner = w.first(big);
            let note = [b"Nikon\0\x02\x11\0\0".as_slice(), &inner].concat();
            let mut w = TiffW::new(true);
            let at = w.data(&note);
            let pix = w.data(b"PIXEL1");
            let exif = w.ifd((0..4_000).map(|_| (0x927C, (7u16, note.len() as u32, w.n32(at).to_vec()))).collect()).0;
            let mut ifd0 = w.picture(2, pix);
            ifd0.extend([(0x010F, TiffW::ascii(b"NIKON")), (0x8769, w.long(&[exif]))]);
            let ifd0 = w.ifd(ifd0).0;
            w.first(ifd0)
        }));
        for (what, bytes) in cases {
            let ext = if what.contains("Nikon") { "nef" } else { "cr2" };
            let answer = within(20, move || strip_for_send(ext, bytes).map(|_| ()));
            assert!(matches!(answer, Some(Err(_))), "{what}: {answer:?}");
        }
        for (ext, raw) in [("nef", cameras().into_iter().find(|c| c.0 == "nef").unwrap().1), ("orf", orf(true)), ("cr3", cr3_with_location())] {
            for k in 0..raw.len() {
                for v in [0u8, 0x01, 0xFF, raw[k] ^ 0x80] {
                    let mut d = raw.clone();
                    d[k] = v;
                    assert!(std::panic::catch_unwind(move || strip_for_send(ext, d)).is_ok(), "{ext}: panic at {k}={v}");
                }
                let d = raw[..k].to_vec();
                assert!(std::panic::catch_unwind(move || strip_for_send(ext, d)).is_ok(), "{ext}: panic cut at {k}");
            }
        }
    }

    const CANON_UUID_BYTES: [u8; 16] = [0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48];
    const XMP_UUID_BYTES: [u8; 16] = [0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC];

    fn tiff_of(le: bool, entries: Vec<(u16, Val)>) -> Vec<u8> {
        let mut w = TiffW::new(le);
        let ifd = w.ifd(entries).0;
        w.first(ifd)
    }

    /// The four metadata TIFFs of a CR3: IFD0, Exif (with a user comment
    /// naming [`LOCATION`]), the Canon maker note, and GPS.
    pub(crate) fn cr3_parts() -> [Vec<u8>; 4] {
        [
            tiff_of(true, vec![(0x010F, TiffW::ascii(b"Canon")), (0x0110, TiffW::ascii(b"MODEL"))]),
            tiff_of(
                true,
                vec![
                    (0x9003, TiffW::ascii(b"2026:12:04 10:00:00")),
                    (0xA431, TiffW::ascii(b"SERIAL123")),
                    (0x9286, TiffW::undef(&[b"ASCII\0\0\0".as_slice(), LOCATION].concat())),
                ],
            ),
            tiff_of(true, vec![(0x0001, TiffW::undef(b"CANON-CAMERA-SETTINGS-WB"))]),
            tiff_of(true, vec![(0x0000, (1, 4, vec![2, 3, 0, 0])), (0x0001, TiffW::ascii(b"N")), (0x001B, TiffW::undef(LOCATION))]),
        ]
    }

    /// A CR3 as an EOS camera writes one: Canon's metadata box in `moov`, an
    /// XMP box and the raw data.
    pub(crate) fn cr3_with(parts: &[Vec<u8>; 4]) -> Vec<u8> {
        let canon = [
            CANON_UUID_BYTES.as_slice(),
            &bx(b"CNCV", b"CanonCR3_001/00.09.00/00.00.00"),
            &bx(b"CMT1", &parts[0]),
            &bx(b"CMT2", &parts[1]),
            &bx(b"CMT3", &parts[2]),
            &bx(b"CMT4", &parts[3]),
            &bx(b"THMB", b"\0\0\0\0small picture"),
        ]
        .concat();
        let moov = bx(b"moov", &[bx(b"uuid", &canon), bx(b"mvhd", &[0; 100])].concat());
        let xmp = bx(b"uuid", &[XMP_UUID_BYTES.as_slice(), b"<?xpacket begin?><x:xmpmeta>", LOCATION].concat());
        [bx(b"ftyp", b"crx \0\0\0\x01crx isom"), moov, xmp, bx(b"mdat", b"RAWRAW-CRX-DATA")].concat()
    }

    pub(crate) fn cr3_with_location() -> Vec<u8> {
        cr3_with(&cr3_parts())
    }

    /// A CR3 loses its GPS box's content, its XMP box and the free text of its
    /// Exif; its IFD0, maker note, raw data and every offset stay.
    #[test]
    fn a_cr3_loses_its_gps_and_xmp_and_keeps_the_rest() {
        let cr3 = cr3_with_location();
        assert!(holds(&cr3, LOCATION));
        let out = vault_bytes_for("IMG_0001.CR3", &cr3).expect("a CR3 cleans");
        assert_eq!(out.len(), cr3.len());
        assert!(!holds(&out, LOCATION) && !holds(&out, b"xmpmeta"), "a CR3 keeps its location");
        let [ifd0, exif, note, gps] = cr3_parts();
        for keep in [&ifd0, &note, &b"RAWRAW-CRX-DATA".to_vec(), &b"CanonCR3_001/00.09.00/00.00.00".to_vec()] {
            let k = at(&cr3, keep);
            assert_eq!(out[k..k + keep.len()], keep[..], "{}", String::from_utf8_lossy(keep));
        }
        let k = at(&cr3, &exif);
        assert!(!holds(&out, b"SERIAL123") && !holds(&out, b"2026:12:04"), "the Exif box keeps its serial or time");
        assert!(out[k..k + exif.len()].starts_with(b"II*\0"), "the Exif box stays a TIFF");
        let k = at(&cr3, &gps);
        let mut empty = b"II*\0\x08\0\0\0".to_vec();
        empty.resize(gps.len(), 0);
        assert_eq!(out[k..k + gps.len()], empty[..], "the GPS box holds an empty GPS IFD");
        let x = at(&cr3, &XMP_UUID_BYTES) - 8;
        assert_eq!(&out[x + 4..x + 8], b"free", "the XMP box becomes padding");
        assert_eq!(strip_for_send("cr3", out.clone()).unwrap(), out, "a cleaned CR3 is clean");
    }

    /// A CR3 this cannot walk with certainty is refused.
    #[test]
    fn a_cr3_that_cannot_be_walked_is_refused() {
        let [ifd0, exif, note, gps] = cr3_parts();
        let cr3 = cr3_with_location();
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        cases.push(("another brand", {
            let mut d = cr3.clone();
            d[8..12].copy_from_slice(b"isom");
            d
        }));
        cases.push(("no Canon box", {
            let mut d = cr3.clone();
            let u = at(&d, &CANON_UUID_BYTES);
            d[u] ^= 1;
            d
        }));
        cases.push(("a GPS box too short for a TIFF", cr3_with(&[ifd0.clone(), exif.clone(), note.clone(), b"II*\0".to_vec()])));
        cases.push(("a GPS box that is no TIFF", cr3_with(&[ifd0.clone(), exif.clone(), note.clone(), [b"XX".as_slice(), &gps[2..]].concat()])));
        cases.push(("an Exif box that does not parse", cr3_with(&[ifd0.clone(), b"II*\0\xFF\xFF\0\0".to_vec(), note, gps])));
        cases.push(("a box past the end", cr3[..cr3.len() - 4].to_vec()));
        cases.push(("XMP outside any box", [cr3.clone(), b"<x:xmpmeta>".to_vec(), LOCATION.to_vec()].concat()));
        for (what, bytes) in cases {
            let answer = within(20, move || strip_for_send("cr3", bytes).map(|_| ()));
            assert!(matches!(answer, Some(Err(_))), "{what}: {answer:?}");
        }
    }

    /// A GPS IFD's next IFD is a GPS IFD too, and is emptied with it.
    #[test]
    fn a_chain_of_gps_ifds_loses_every_link() {
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let second = w.ifd(vec![(0x001B, TiffW::undef(LOCATION))]).0;
        let (gps, next) = w.ifd(vec![(0x0000, (1, 4, vec![2, 3, 0, 0]))]);
        w.set32(next, second);
        let mut ifd0 = w.picture(2, pix);
        ifd0.extend([(0x010F, TiffW::ascii(b"Canon")), (0x8825, w.long(&[gps]))]);
        let ifd0 = w.ifd(ifd0).0;
        let raw = w.first(ifd0);
        let out = strip_for_send("cr2", raw).expect("cleans");
        assert!(!holds(&out, LOCATION), "the second GPS IFD keeps its location");
    }

    /// A GoPro raw is a DNG and takes the DNG strip.
    #[test]
    fn a_gopro_raw_takes_the_dng_strip() {
        let dng = super::hol277::dng_with_gps();
        assert_eq!(strip_for_send("GPR", dng.clone()), strip_for_send("dng", dng));
    }

    /// A Canon raw whose IFD0 and Exif IFD also hold the given tags, with
    /// `note` as its maker note.
    fn canon_raw(ifd0_extra: Vec<(u16, Val)>, exif_extra: Vec<(u16, Val)>, note: Option<&[u8]>) -> Vec<u8> {
        let mut w = TiffW::new(true);
        let pix = w.data(b"PIXEL1");
        let mut e = exif_extra;
        if let Some(n) = note {
            e.push((0x927C, TiffW::undef(n)));
        }
        let exif = w.ifd(e).0;
        let mut ifd0 = w.picture(2, pix);
        ifd0.push((0x010F, TiffW::ascii(b"Canon")));
        ifd0.extend(ifd0_extra);
        ifd0.push((0x8769, w.long(&[exif])));
        let ifd0 = w.ifd(ifd0).0;
        w.first(ifd0)
    }

    fn naming(prefix: &[u8]) -> Val {
        TiffW::ascii(&[prefix, LOCATION].concat())
    }

    /// The free text tags beside the description that editors fill (a path,
    /// a title, a computer's name) are zeroed like it.
    #[test]
    fn free_text_tags_that_can_name_a_place_are_zeroed() {
        for (what, ifd0, exif) in [
            ("ImageTitle", vec![], vec![(0xA436, naming(b"Sunset at "))]),
            ("Photographer", vec![], vec![(0xA437, naming(b"Studio "))]),
            ("ImageEditor", vec![], vec![(0xA438, naming(b"Hotel desk "))]),
            ("DocumentName", vec![(0x010D, naming(b"C:/Trips/"))], vec![]),
            ("PageName", vec![(0x011D, naming(b"page "))], vec![]),
            ("HostComputer", vec![(0x013C, naming(b"cabin-"))], vec![]),
        ] {
            let raw = canon_raw(ifd0, exif, None);
            assert!(holds(&raw, LOCATION), "precondition: {what}");
            let out = strip_for_send("cr2", raw).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(!holds(&out, LOCATION), "{what} leaves with a place");
        }
    }

    /// Sony's pixel-shift raw is TIFF like an ARW and is cleaned like one.
    #[test]
    fn a_sony_pixel_shift_arq_is_cleaned_as_an_arw() {
        let arq = raw_with_location(true, b"SONY", SONY_NOTE);
        assert!(strips_on_send("arq") && strips_on_send("ARQ"));
        let out = vault_bytes_for("pixelshift.ARQ", &arq).expect("an ARQ cleans");
        assert!(!holds(&out, LOCATION));
        assert_eq!(strip_for_send("arq", arq.clone()), strip_for_send("arw", arq));
    }

    /// An Olympus note's manometer (pressure, and the altitude or depth it
    /// gives) is zeroed at the note's own base, as a Nikon note's altitude is;
    /// the rest of the note stays.
    #[test]
    fn an_olympus_note_loses_its_manometer_reading() {
        for (le, om) in [(true, false), (false, false), (true, true), (false, true)] {
            let note = olympus_note(le, om);
            let raw = orf_with(le, &note);
            assert!(holds(&raw, OLYMPUS_ALTITUDE) && holds(&raw, OLYMPUS_PRESSURE));
            let out = strip_for_send("orf", raw.clone()).unwrap_or_else(|e| panic!("{le} {om}: {e}"));
            assert!(!holds(&out, OLYMPUS_ALTITUDE), "{le} {om}: the altitude stays");
            assert!(!holds(&out, OLYMPUS_PRESSURE), "{le} {om}: the pressure stays");
            for keep in [b"OLYWBLVL".as_slice(), b"2026:12:04 09:00:00"] {
                assert!(holds(&out, keep), "{le} {om}: {} went", String::from_utf8_lossy(keep));
            }
        }
    }

    /// An Olympus note this cannot walk with certainty is refused.
    #[test]
    fn an_olympus_note_that_cannot_be_walked_is_refused() {
        let good = olympus_note(true, false);
        let mut block = good.clone();
        // The camera settings stored inside an undefined block: where its
        // values start is not certain.
        let settings = u32::from_le_bytes(block[12 + 2 + 12 + 8..12 + 2 + 12 + 12].try_into().unwrap());
        block[12 + 2 + 12 + 2..12 + 2 + 12 + 4].copy_from_slice(&7u16.to_le_bytes());
        block[12 + 2 + 12 + 4..12 + 2 + 12 + 8].copy_from_slice(&80u32.to_le_bytes());
        block[12 + 2 + 12 + 8..12 + 2 + 12 + 12].copy_from_slice(&settings.to_le_bytes());
        let mut two = good.clone();
        two[12 + 2 + 12 + 4] = 2;
        let mut shorts = good.clone();
        shorts[12 + 2 + 12 + 2] = 3;
        for (what, note) in [
            ("a table past the note", [b"OLYMPUS\0II\x03\0\xFF\x7F".as_slice(), &[0; 20]].concat()),
            // Empty tables, which would read in either order.
            ("no byte order", b"OLYMPUS\0XX\x03\0\0\0\0\0\0\0".to_vec()),
            ("an OM note of no byte order", b"OM SYSTEM\0\0\0XX\x04\0\0\0\0\0\0\0".to_vec()),
            ("camera settings in a block", block),
            ("two camera settings pointers", two),
            ("camera settings of another type", shorts),
            ("an unknown Olympus header", [b"OLYMPIA\0".as_slice(), &good[8..]].concat()),
            ("altitude past the note", good[..at(&good, OLYMPUS_ALTITUDE) + 4].to_vec()),
        ] {
            assert!(strip_for_send("orf", orf_with(true, &note)).is_err(), "{what}");
        }
    }

    /// Every mark the backstop knows refuses a raw that still holds it where
    /// the clean does not look (here, inside a Canon maker note).
    #[test]
    fn every_metadata_mark_left_refuses_the_raw() {
        let utf16 = |s: &[u8], le: bool| -> Vec<u8> { s.iter().flat_map(|c| if le { [*c, 0] } else { [0, *c] }).collect() };
        let app1 = |head: &[u8]| [vec![0xFF, 0xD8], super::hol277::jpeg_segment(0xE1, &[head, LOCATION].concat())].concat();
        for (what, tail) in [
            ("Exif", app1(b"Exif\0\0")),
            ("Exif with any pad byte", app1(b"Exif\0\xFF")),
            ("an XMP packet", [b"<?xpacket begin?>".as_slice(), LOCATION].concat()),
            ("XMP metadata", [b"<x:xmpmeta>".as_slice(), LOCATION].concat()),
            ("XMP's namespace", [b"'http://ns.adobe.com/xap/1.0/'".as_slice(), LOCATION].concat()),
            ("bare RDF", [b"<rdf:RDF xmlns:exif='http://ns.adobe.com/exif/1.0/' exif:GPSLatitude='".as_slice(), LOCATION].concat()),
            ("UTF-16LE XMP", [utf16(b"<?xpacket begin", true), LOCATION.to_vec()].concat()),
            ("UTF-16BE XMP", [utf16(b"<?xpacket begin", false), LOCATION.to_vec()].concat()),
            ("a Photoshop APP13", [b"Photoshop 3.0\0".as_slice(), LOCATION].concat()),
            ("a bare IPTC resource", [b"8BIM\x04\x04\0\0".as_slice(), LOCATION].concat()),
        ] {
            let note = [CANON_NOTE, &tail].concat();
            assert!(strip_for_send("cr2", canon_raw(vec![], vec![], Some(&note))).is_err(), "{what}");
        }
        let plain = strip_for_send("cr2", canon_raw(vec![], vec![], Some(CANON_NOTE)));
        assert!(plain.is_ok(), "control: a note without a mark cleans");
    }

    /// Who took a raw and when leave with it no more than with any other
    /// picture: the identity and time tags outside the maker note are zeroed,
    /// in every IFD the clean walks; Make, Model and the maker note stay.
    #[test]
    fn identity_and_time_tags_outside_the_maker_note_are_zeroed() {
        let id = |tag: u16| -> (u16, Val) { (tag, TiffW::ascii(format!("WHO-OR-WHEN-{tag:04X}").as_bytes())) };
        let ifd0_tags = [0x0132, 0x013B, 0x8298, 0x882A, 0x9211, 0x9213, 0xC62F, 0xC68B, 0xFDE8, 0xFDE9, 0xFE4C];
        let exif_tags = [0x9003, 0x9004, 0x9010, 0x9011, 0x9012, 0x9290, 0x9291, 0x9292, 0xA420, 0xA430, 0xA431, 0xA435];
        let raw = canon_raw(
            ifd0_tags.iter().map(|t| id(*t)).chain([(0x0110, TiffW::ascii(b"EOS MODEL"))]).collect(),
            exif_tags.iter().map(|t| id(*t)).chain([(0x9214, (3, 2, b"TZIN".to_vec()))]).collect(),
            Some(CANON_NOTE),
        );
        let out = strip_for_send("cr2", raw.clone()).expect("cleans");
        for tag in ifd0_tags.iter().chain(&exif_tags) {
            let v = format!("WHO-OR-WHEN-{tag:04X}");
            assert!(holds(&raw, v.as_bytes()), "precondition {tag:04X}");
            assert!(!holds(&out, v.as_bytes()), "{tag:04X} leaves with the raw");
        }
        for keep in [b"Canon".as_slice(), b"EOS MODEL", CANON_NOTE, b"TZIN", b"PIXEL1"] {
            assert!(holds(&out, keep), "{} went", String::from_utf8_lossy(keep));
        }
        // An inline value and a page reached as a sub-IFD lose them too.
        let mut w = TiffW::new(false);
        let pix = w.data(b"PIXEL1");
        let mut sub = w.picture(2, pix);
        sub.extend([(0x9003, TiffW::ascii(b"SUB-IFD-TIME")), (0x882A, (3, 2, b"TZON".to_vec()))]);
        let sub = w.ifd(sub).0;
        let mut ifd0 = w.picture(2, pix);
        ifd0.extend([(0x010F, TiffW::ascii(b"SONY")), (0x014A, w.long(&[sub]))]);
        let ifd0 = w.ifd(ifd0).0;
        let out = strip_for_send("arw", w.first(ifd0)).expect("cleans");
        assert!(!holds(&out, b"SUB-IFD-TIME") && !holds(&out, b"TZON"), "a sub-IFD keeps who or when");
    }
}


/// Offsets and sizes a file chooses never wrap a sum: a box or field that
/// would reach past the end of memory is no box, and the file is judged as
/// damage.
#[cfg(test)]
mod offset_sums {
    use super::*;

    /// An `ftyp`, a `moov` claiming `size` bytes in a 64-bit size field, then
    /// a sound track's handler where a damaged movie's scan finds it.
    fn ftyp_then_huge_box(size: u64) -> Vec<u8> {
        let mut d = 16u32.to_be_bytes().to_vec();
        d.extend_from_slice(b"ftypisom\0\0\0\0");
        d.extend_from_slice(&1u32.to_be_bytes());
        d.extend_from_slice(b"moov");
        d.extend_from_slice(&size.to_be_bytes());
        d.extend_from_slice(b"hdlr\0\0\0\0\0\0\0\0soun");
        d
    }

    /// A box past the file's end is a movie cut short, never summed: its walk
    /// refuses it under every name. Changed in 0.15 (HOL-SEC-287): such bytes
    /// were claimed by no format and left whole under a name like `.bin`.
    #[test]
    fn a_box_with_a_64_bit_size_past_u64_is_refused() {
        let len = ftyp_then_huge_box(0).len() as u64;
        // The first three wrapped the old `i + n` to under the file's length.
        for size in [u64::MAX, u64::MAX - 7, u64::MAX - 15, 1 << 63] {
            let d = ftyp_then_huge_box(size);
            assert!(known_box(&d, 16, AFTER_FTYP), "{size:#x}: a movie cut short");
            assert_eq!(content_of(&d), Some(Content::Sound), "{size:#x}");
            for ext in ["bin", "m4a", "jpg", "mp4", ""] {
                assert!(strip_for_send(ext, d.clone()).is_err(), "{size:#x} .{ext}: refused");
            }
            // A QuickTime movie without `ftyp` reads its second box the same way.
            let mut qt = 8u32.to_be_bytes().to_vec();
            qt.extend_from_slice(b"wide");
            qt.extend_from_slice(&d[16..]);
            assert!(known_box(&qt, 8, QUICKTIME_FIRST), "{size:#x}: QuickTime");
            assert!(strip_for_send("bin", qt).is_err(), "{size:#x}: QuickTime");
        }
        let fits = ftyp_then_huge_box(len - 16);
        assert!(known_box(&fits, 16, AFTER_FTYP));
        // Any other kind must fit, and a size that wraps the sum never does.
        for size in [u64::MAX, u64::MAX - 7, u64::MAX - 15, 1 << 63, len - 15] {
            let mut free = ftyp_then_huge_box(size);
            free[20..24].copy_from_slice(b"free");
            assert!(!known_box(&free, 16, AFTER_FTYP), "{size:#x}: free");
            assert_eq!(content_of(&free), None, "{size:#x}: free");
        }
        // A size under its own header is no box.
        let mut short = ftyp_then_huge_box(15);
        assert!(!known_box(&short, 16, AFTER_FTYP));
        short[16..20].copy_from_slice(&7u32.to_be_bytes());
        assert!(!known_box(&short, 16, AFTER_FTYP));
    }

    #[test]
    fn a_read_at_the_end_of_the_address_space_is_truncated() {
        let d = ftyp_then_huge_box(64);
        for back in 0..=16 {
            let i = usize::MAX - back;
            assert!(!known_box(&d, i, AFTER_FTYP), "known_box at MAX-{back}");
            assert!(be16(&d, i).is_err() && be32(&d, i).is_err() && le32(&d, i).is_err(), "MAX-{back}");
            assert!(be_sized(&d, i, 8).is_err(), "be_sized at MAX-{back}");
        }
    }

    /// Offsets read as 32 bits sum past `usize` only on a 32-bit build (the
    /// arm32 Android library): there each must read as damage too.
    #[test]
    fn a_32_bit_offset_at_its_limit_reads_as_damage() {
        for off in [u32::MAX, u32::MAX - 1, u32::MAX - 3, u32::MAX - 26, u32::MAX - 27, u32::MAX - 29] {
            // An Exif IFD at the top of the range holds no orientation.
            let mut tiff = b"MM\0\x2A".to_vec();
            tiff.extend_from_slice(&off.to_be_bytes());
            tiff.extend_from_slice(&[0; 16]);
            assert_eq!(exif_orientation(&tiff), None, "Exif IFD at {off:#x}");
            // A CRW heap whose directory would end past the end of memory.
            let mut crw = b"II\x1a\0\0\0HEAPCCDR".to_vec();
            crw.extend_from_slice(&[0; 32]);
            crw.extend_from_slice(&off.to_le_bytes());
            assert!(!crw_directory(&crw), "CRW directory at {off:#x}");
            assert_eq!(strip_for_send("bin", crw.clone()).as_deref(), Ok(crw.as_slice()), "CRW at {off:#x}");
            // A Photoshop file whose resources start there.
            let mut psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03\0\0\0\x10\0\0\0\x10\0\x08\0\x03".to_vec();
            psd.extend_from_slice(&off.to_be_bytes());
            psd.extend_from_slice(&[0; 16]);
            assert!(strip_psd(&psd).is_err(), "PSD resources at {off:#x}");
        }
    }
}

#[cfg(test)]
mod hol287 {
    //! HOL-SEC-287: a movie of sound whose walk fails is refused unless the
    //! walk still proves it clean.
    use super::fixtures::{bx, full, put_in, sound_with_tags, LOCATION, SONG_TITLE};
    use super::hol277::holds;
    use super::*;

    /// A 3GPP `loci` box naming `LOCATION`.
    fn loci() -> Vec<u8> {
        full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0, 0], &[0x00, 0x25, 0x00, 0x00], &[0xFF, 0x85, 0x00, 0x00], &[0; 4], b"earth\0\0"].concat())
    }

    /// The box of `kind` at its `nth` header in `d`.
    fn at(d: &[u8], kind: &[u8; 4], nth: usize) -> Range<usize> {
        let k = d.windows(4).enumerate().filter(|(_, w)| w == kind).nth(nth).expect("box").0 - 4;
        k..k + u32::from_be_bytes(d[k..k + 4].try_into().unwrap()) as usize
    }

    /// A healthy song with a `loci` in `moov`'s `udta`.
    fn located_song() -> Vec<u8> {
        put_in(&sound_with_tags(b"M4A ", false), &[b"moov", b"udta"], &loci())
    }

    fn cut(d: &[u8], n: usize) -> Vec<u8> {
        d[..d.len() - n].to_vec()
    }

    fn leaks(out: &Result<Vec<u8>, String>) -> bool {
        out.as_ref().is_ok_and(|b| holds(b, LOCATION) || holds(b, b"loci"))
    }

    /// The headline: a recording written `moov` first and stopped mid-`mdat`
    /// kept its `loci`, as it did with the `loci` in a track's `udta`.
    #[test]
    fn a_damaged_movie_of_sound_holding_loci_is_refused() {
        let song = located_song();
        assert!(!leaks(&strip_for_send("m4a", song.clone())), "precondition: a whole song loses its loci");
        let in_track = put_in(&sound_with_tags(b"M4A ", false), &[b"moov", b"trak"], &bx(b"udta", &loci()));
        for (what, d) in [("moov udta", song), ("track udta", in_track)] {
            for name in ["m4a", "", "bin", "3ga"] {
                let out = strip_for_send(name, cut(&d, 5));
                assert!(out.is_err(), "{what} .{name}: a recording cut in its mdat, loci left: {}", leaks(&out));
            }
        }
    }

    /// A real ffmpeg recording (`mdat` first) cut inside its `moov`: the walk
    /// fails, and the `loci` near its end left with the file.
    #[test]
    fn a_real_recording_cut_inside_its_movie_is_refused() {
        let d = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/image_check_fixtures/sound_isom_cover.m4a")).expect("fixture");
        let loci_at = d.windows(4).position(|w| w == b"loci").expect("loci") - 4;
        for keep in [loci_at + 8, loci_at + 20, d.len() - 1] {
            let out = strip_for_send("m4a", d[..keep].to_vec());
            assert!(out.as_ref().is_err(), "cut at {keep}: {:?}", out.as_ref().map(|b| holds(b, b"loci")));
        }
    }

    /// A recorder key list naming a location under a name too long for the
    /// marker scan; `broken` leaves it in neither layout.
    fn long_key_meta(broken: bool) -> Vec<u8> {
        let name = [&b"com.example.location."[..], &[b'x'; 300]].concat();
        let keys = full(b"keys", 0, &[&[0, 0, 0, 1][..], &bx(b"mdta", &name)].concat());
        let ilst = bx(b"ilst", &bx(&[0, 0, 0, 1], &bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], LOCATION].concat())));
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat());
        let junk = if broken { vec![1, 2, 3] } else { Vec::new() };
        full(b"meta", 0, &[hdlr, keys, ilst, junk].concat())
    }

    /// A movie whose walk fails inside `moov` (a track overrunning it, or a
    /// `moov` cut short after its `mdat`) cannot show what lies past the
    /// failure: refused, whatever it holds.
    #[test]
    fn a_movie_of_sound_whose_walk_fails_is_refused() {
        let mut d = located_song();
        let trak = at(&d, b"trak", 0).start;
        d[trak..trak + 4].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
        for name in ["m4a", "bin"] {
            assert!(strip_for_send(name, d.clone()).is_err(), ".{name}");
        }
        // `mdat` first, the `moov` after it cut short: no `mdat` is cut.
        let song = put_in(&sound_with_tags(b"M4A ", false), &[b"moov"], &long_key_meta(false));
        let (ftyp, moov, mdat) = (at(&song, b"ftyp", 0), at(&song, b"moov", 0), at(&song, b"mdat", 0));
        let late = [&song[ftyp], &song[mdat], &song[moov]].concat();
        assert!(strip_for_send("m4a", late.clone()).is_ok_and(|b| !holds(&b, LOCATION)), "precondition: whole, it cleans");
        let out = strip_for_send("m4a", cut(&late, 5));
        assert!(out.is_err(), "the coordinates leave: {}", out.as_ref().is_ok_and(|b| holds(b, LOCATION)));
    }

    /// A recorder key list whose item list does not parse: the location key's
    /// name was blanked, its value stayed, and nothing then named a place.
    #[test]
    fn a_key_list_that_does_not_parse_is_refused() {
        let mut d = sound_with_tags(b"M4A ", true);
        // The recorder's `ilst` follows the iTunes one; its first item overruns.
        let ilst = at(&d, b"ilst", 1);
        d[ilst.start + 8..ilst.start + 12].copy_from_slice(&0x7FFFu32.to_be_bytes());
        let out = strip_for_send("m4a", d);
        assert!(out.is_err(), "the coordinates leave: {}", out.as_ref().is_ok_and(|b| holds(b, LOCATION)));
    }

    /// A `loci` or a recorder's location key where the walk does not look
    /// refuses the file, as a `©xyz` there did; top-level user data is walked.
    #[test]
    fn a_place_where_the_sound_walk_does_not_look_is_refused() {
        let song = sound_with_tags(b"M4A ", false);
        let key = full(b"keys", 0, &[&[0, 0, 0, 1][..], &bx(b"mdta", b"com.example.capture.location")].concat());
        for hidden in [bx(b"free", &loci()), bx(b"free", &key)] {
            let d = [song.clone(), hidden].concat();
            assert!(strip_for_send("m4a", d).is_err());
        }
        let out = strip_for_send("m4a", [song.clone(), bx(b"udta", &loci())].concat());
        assert!(out.is_ok_and(|b| !holds(&b, LOCATION)), "a loci in a top-level udta");
        let d = put_in(&song, &[b"moov", b"trak", b"mdia"], &bx(b"udta", &loci()));
        assert!(strip_for_send("m4a", d).is_err(), "a loci in a track's media box");
    }

    /// A `meta` beside the tags that parses to no handler hides what it
    /// holds: a key list naming a location under a long name left with it.
    #[test]
    fn a_meta_box_that_does_not_parse_is_refused() {
        let d = put_in(&sound_with_tags(b"M4A ", false), &[b"moov"], &long_key_meta(true));
        let out = strip_for_send("m4a", d);
        assert!(out.is_err(), "the coordinates leave: {}", out.as_ref().is_ok_and(|b| holds(b, LOCATION)));
    }

    /// A Motion JPEG cut inside a later picture's header kept that picture's
    /// bytes whole when they held no Exif or XMP: its comment and maker
    /// blocks (GoPro's GPS sits in APP6) left with it.
    #[test]
    fn a_motion_jpeg_cut_inside_a_later_picture_loses_its_metadata() {
        let first = super::fixtures::jpeg_with_gps(1);
        let first = &first[..first.windows(4).position(|w| w == [0xFF, 0xD9, 0xFF, 0xD8]).expect("eoi") + 2];
        let seg = |m: u8, p: &[u8]| [&[0xFF, m][..], &((p.len() + 2) as u16).to_be_bytes(), p].concat();
        let plain = &first[first.windows(2).position(|w| w == [0xFF, 0xE0]).expect("jfif")..];
        let jfif = 2 + u16::from_be_bytes([plain[2], plain[3]]) as usize;
        let later = |cut: usize| {
            let head = [&[0xFF, 0xD8][..], &plain[..jfif], &seg(0xFE, &[b"shot at ", LOCATION].concat()), &seg(0xE6, &[b"GoPro\0", LOCATION].concat())].concat();
            [head, plain[jfif..jfif + cut].to_vec()].concat()
        };
        for cut in [0, 1, 2, 3, 10] {
            let out = strip_for_send("mjpeg", [first.to_vec(), later(cut)].concat());
            assert!(out.as_ref().is_ok_and(|b| !holds(b, LOCATION)), "cut {cut}: {:?}", out.as_ref().map(|b| holds(b, LOCATION)));
        }
        // Cut inside a block a sent JPEG drops: refused.
        let cut = [first.to_vec(), [&[0xFF, 0xD8][..], &plain[..jfif], &[0xFF, 0xFE, 0, 40], b"shot at "].concat()].concat();
        assert!(strip_for_send("mjpeg", cut).is_err());
        // Damaged rather than cut, before blocks a sent JPEG drops: a kept
        // kind's length under 2, or no marker where one belongs. Refused.
        let rest = [seg(0xFE, &[b"shot at ", LOCATION].concat()), seg(0xE6, &[b"GoPro\0", LOCATION].concat()), plain[jfif..].to_vec()].concat();
        for damage in [&[0xFF, 0xDB, 0, 0][..], &[0xFF, 0xDB, 0, 1], &[0x00]] {
            let later = [&[0xFF, 0xD8][..], &plain[..jfif], damage, &rest].concat();
            let out = strip_for_send("mjpeg", [first.to_vec(), later].concat());
            assert!(out.is_err(), "damage {damage:?}: {:?}", out.as_ref().map(|b| holds(b, LOCATION)));
        }
        // A kept kind cut short ends the stream: nothing past the walk leaves.
        let icc = [&[0xFF, 0xE2, 0x10, 0][..], b"ICC_PROFILE\0<?xpacket ", LOCATION].concat();
        let cut = [first.to_vec(), [&[0xFF, 0xD8][..], &plain[..jfif], &icc].concat()].concat();
        let out = strip_for_send("mjpeg", cut).expect("a cut stream");
        assert!(!holds(&out, LOCATION) && !holds(&out, b"ICC_PROFILE"));
    }

    /// A minimal picture after its SOI: tables, frame, scan, data, EOI.
    fn tables_and_scan() -> Vec<u8> {
        let seg = |m: u8, p: &[u8]| [&[0xFF, m][..], &((p.len() + 2) as u16).to_be_bytes(), p].concat();
        let dqt = seg(0xDB, &[0u8; 65]);
        let sof = seg(0xC0, &[8, 0, 8, 0, 16, 1, 1, 0x11, 0]);
        let dht = seg(0xC4, &[0u8; 17]);
        let sos = seg(0xDA, &[1, 1, 0, 0, 63, 0]);
        [dqt, sof, dht, sos, vec![0x12, 0x34, 0xFF, 0x00, 0x56, 0x78, 0xFF, 0xD9]].concat()
    }

    fn jpeg_seg(m: u8, p: &[u8]) -> Vec<u8> {
        [&[0xFF, m][..], &((p.len() + 2) as u16).to_be_bytes(), p].concat()
    }

    fn clean_picture() -> Vec<u8> {
        [vec![0xFF, 0xD8], jpeg_seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"), tables_and_scan()].concat()
    }

    /// A picture whose comment and GoPro block name `LOCATION`; no Exif or XMP.
    fn gopro_picture() -> Vec<u8> {
        let head = [jpeg_seg(0xFE, &[b"shot at ", LOCATION].concat()), jpeg_seg(0xE6, &[b"GoPro\0", LOCATION].concat())].concat();
        [vec![0xFF, 0xD8], jpeg_seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"), head, tables_and_scan()].concat()
    }

    /// A later picture whose walk stops before its end: a kept block's length
    /// raised past the file's end, or a missing EOI before the next picture.
    /// What the walk did not read never leaves (review M3).
    #[test]
    fn a_motion_jpeg_damaged_inside_a_later_picture_sends_nothing_unwalked() {
        for bad in [0x0100u16, 0x1010, 0x8010, 0xFFF0] {
            let mut p2 = gopro_picture();
            p2[4..6].copy_from_slice(&bad.to_be_bytes());
            for d in [[clean_picture(), p2.clone()].concat(), [clean_picture(), p2, clean_picture()].concat()] {
                let out = strip_for_send("mjpeg", d);
                assert!(!out.as_ref().is_ok_and(|b| holds(b, LOCATION)), "JFIF length {bad:#x}");
            }
        }
        let jfif = jpeg_seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        let mut dqt = jpeg_seg(0xDB, &[0u8; 65]);
        dqt[2..4].copy_from_slice(&0x4000u16.to_be_bytes());
        let p2 = [vec![0xFF, 0xD8], jfif, dqt, gopro_picture()[2..].to_vec()].concat();
        let out = strip_for_send("mjpeg", [clean_picture(), p2].concat());
        assert!(out.is_ok_and(|b| !holds(&b, LOCATION)), "DQT length");
        // A picture without its EOI, then a picture with metadata of its own,
        // short or longer than a block length reaches.
        let no_eoi = clean_picture()[..clean_picture().len() - 2].to_vec();
        let mut long = gopro_picture();
        let n = long.len() - 2;
        long.splice(n..n, std::iter::repeat_n(0x11, 70_000));
        for next in [gopro_picture(), long] {
            for ext in ["jpg", "mjpeg", ""] {
                let out = strip_for_send(ext, [clean_picture(), no_eoi.clone(), next.clone()].concat());
                assert!(out.is_ok_and(|b| !holds(&b, LOCATION)), "missing EOI .{ext}, next {}", next.len());
            }
        }
    }

    /// An honest recording cut short with no place keeps its bytes but its
    /// header times, and a healthy one still loses only its place and times.
    #[test]
    fn a_clean_recording_cut_short_keeps_its_bytes() {
        let song = cut(&sound_with_tags(b"M4A ", false), 5);
        assert_eq!(strip_for_send("m4a", song.clone()), Ok(super::fixtures::undated(&song)));
        let d = located_song();
        let out = strip_for_send("m4a", d.clone()).expect("cleans");
        assert!(!holds(&out, LOCATION) && holds(&out, SONG_TITLE) && out.len() == d.len());
    }

    /// Every damaged copy of a located recording (each cut, five values at
    /// each byte) leaves without its place, under a sound name or none. Only
    /// damage to the place's own name (the `©xyz` kind, the word "location"
    /// in its key) unnames it; under `.bin` a damaged `ftyp` or `moov` header
    /// is bytes no format claims (review H1, L5).
    #[test]
    fn every_damaged_copy_of_a_located_recording_is_refused_or_clean() {
        let d = sound_with_tags(b"M4A ", true);
        let xyz = d.windows(4).position(|w| w == b"\xA9xyz").expect("xyz");
        let word = d.windows(8).position(|w| w == b"location").expect("key");
        let moov = d.windows(4).position(|w| w == b"moov").expect("moov");
        let named = |k: usize| (xyz..xyz + 4).contains(&k) || (word..word + 8).contains(&k);
        for ext in ["m4a", "3ga", "bin"] {
            let unclaimed = |k: usize| ext == "bin" && (k < 8 || (moov..moov + 4).contains(&k));
            for k in 0..d.len() {
                let mut copies = vec![d[..k].to_vec()];
                for v in [0x00, 0x01, 0x7F, 0xFF, d[k] ^ 0x80] {
                    if v != d[k] {
                        let mut c = d.clone();
                        c[k] = v;
                        copies.push(c);
                    }
                }
                for c in copies {
                    let out = strip_for_send(ext, c);
                    if !named(k) && !unclaimed(k) {
                        assert!(!out.as_ref().is_ok_and(|b| holds(b, LOCATION)), ".{ext} damaged at {k}");
                    }
                }
            }
            // Cut anywhere inside its movie: refused.
            let end = moov - 4 + u32::from_be_bytes(d[moov - 4..moov].try_into().unwrap()) as usize;
            for k in moov + 4..end {
                assert!(strip_for_send(ext, d[..k].to_vec()).is_err(), ".{ext} cut at {k}");
            }
        }
        // QuickTime without `ftyp`, its movie first and cut inside it: bytes no
        // format claims, refused under a sound name.
        let qt = d[moov - 4..].to_vec();
        for k in 8..end_of_moov(&qt) {
            assert!(strip_for_send("m4a", qt[..k].to_vec()).is_err(), "QuickTime cut at {k}");
        }
        // A sound name over bytes no format claims is damage; a raw AAC stream is not.
        assert!(strip_for_send("m4a", b"not a recording at all".to_vec()).is_err());
        let adts = vec![0xFF, 0xF1, 0x50, 0x80, 0x02, 0x1F, 0xFC, 1, 2, 3];
        assert_eq!(strip_for_send("aac", adts.clone()), Ok(adts));
    }

    fn end_of_moov(d: &[u8]) -> usize {
        u32::from_be_bytes(d[..4].try_into().unwrap()) as usize
    }

    /// A recording laid out `mdat` first whose `mdat` size runs past the end
    /// hides its whole movie: nothing was walked, so it is refused (review M2).
    #[test]
    fn an_mdat_first_recording_whose_mdat_runs_past_the_end_is_refused() {
        let song = sound_with_tags(b"M4A ", false);
        let span = |kind: &[u8; 4]| at(&song, kind, 0);
        let (f, m, md) = (span(b"ftyp"), span(b"moov"), span(b"mdat"));
        let whole = [&song[f.clone()], &song[md], &song[m]].concat();
        assert!(strip_for_send("m4a", whole.clone()).is_ok());
        let mut damaged = whole;
        damaged[f.end..f.end + 4].copy_from_slice(&0x0010_0000u32.to_be_bytes());
        assert!(strip_for_send("m4a", damaged).is_err());
        // Moov first and cut in its samples stays the one cut read as whole.
        let clean = cut(&song, 5);
        assert_eq!(strip_for_send("m4a", clean.clone()), Ok(super::fixtures::undated(&clean)));
    }

    /// User data at the top level is walked as a sound's own (review L6).
    #[test]
    fn a_place_in_top_level_user_data_is_cleaned() {
        let song = sound_with_tags(b"M4A ", false);
        let big_loci = full(b"loci", 0, &[&[0x15, 0xC7][..], LOCATION, &[0; 14], b"earth\0", &vec![b'n'; 70_000], b"\0"].concat());
        for extra in [long_key_meta(false), bx(b"udta", &long_key_meta(false)), bx(b"udta", &big_loci)] {
            let out = strip_for_send("m4a", [song.clone(), extra].concat());
            assert!(out.as_ref().is_ok_and(|b| !holds(b, LOCATION)), "{:?}", out.map(|b| holds(&b, LOCATION)));
        }
        // Cut short, it is no `mdat` cut in its samples: refused.
        let d = [song, bx(b"udta", &long_key_meta(false))].concat();
        assert!(strip_for_send("m4a", cut(&d, 5)).is_err());
    }

    /// A recorder's key list holding a second value list or a second key list:
    /// only the first of each was read, so what another held or named left with
    /// the file. Refused (e16-sound review residual).
    #[test]
    fn a_key_list_with_a_second_key_or_value_list_is_refused() {
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat());
        let keys = |names: &[&[u8]]| {
            let list: Vec<u8> = names.iter().flat_map(|n| bx(b"mdta", n)).collect();
            full(b"keys", 0, &[&(names.len() as u32).to_be_bytes()[..], &list].concat())
        };
        let item = |k: u32, v: &[u8]| bx(&k.to_be_bytes(), &bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], v].concat()));
        let long = [&b"com.example.location."[..], &[b'x'; 300]].concat();
        let iso = &b"com.apple.quicktime.location.ISO6709"[..];
        let song = |m: Vec<u8>| put_in(&sound_with_tags(b"M4A ", false), &[b"moov"], &m);
        let two_lists = full(b"meta", 0, &[hdlr.clone(), keys(&[iso]), bx(b"ilst", &item(1, LOCATION)), bx(b"ilst", &item(1, LOCATION))].concat());
        // The second key list names value 1 a location, under a name the byte scan does not read.
        let two_keys = full(b"meta", 0, &[hdlr.clone(), keys(&[&b"title"[..]]), keys(&[&long[..]]), bx(b"ilst", &item(1, LOCATION))].concat());
        for (what, m) in [("two value lists", two_lists), ("two key lists", two_keys)] {
            let out = strip_for_send("m4a", song(m));
            assert!(out.is_err(), "{what}: the coordinates leave: {}", out.as_ref().is_ok_and(|b| holds(b, LOCATION)));
        }
        let one = full(b"meta", 0, &[hdlr, keys(&[iso]), bx(b"ilst", &item(1, LOCATION))].concat());
        assert!(strip_for_send("m4a", song(one)).is_ok_and(|b| !holds(&b, LOCATION)), "one of each still cleans");
    }

    /// Capture keys whose values cannot be placed refuse the recording: no
    /// item list after blanked names, or a value naming no key (review L5).
    #[test]
    fn capture_keys_whose_values_cannot_be_placed_are_refused() {
        let keys = full(b"keys", 0, &[&[0, 0, 0, 1][..], &bx(b"mdta", b"com.apple.quicktime.location.ISO6709")].concat());
        let item = |k: u32| bx(&k.to_be_bytes(), &bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], LOCATION].concat()));
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat());
        let meta = |tail: Vec<u8>| full(b"meta", 0, &[hdlr.clone(), keys.clone(), tail].concat());
        let song = |m: Vec<u8>| put_in(&sound_with_tags(b"M4A ", false), &[b"moov", b"udta"], &m);
        assert!(strip_for_send("m4a", song(meta(bx(b"ilst", &item(1))))).is_ok_and(|b| !holds(&b, LOCATION)));
        assert!(strip_for_send("m4a", song(meta(bx(b"free", &item(1))))).is_err(), "no ilst");
        for k in [0, 2, 0x8000_0001] {
            assert!(strip_for_send("m4a", song(meta(bx(b"ilst", &item(k))))).is_err(), "index {k}");
        }
    }
}

#[cfg(test)]
mod hol289 {
    //! HOL-SEC-289: a JPEG keeps only the marker segments a decoder reads;
    //! any other kind refuses the file.
    use super::fixtures::LOCATION;
    use super::*;

    fn holds(d: &[u8], needle: &[u8]) -> bool {
        d.windows(needle.len()).any(|w| w == needle)
    }

    fn leaks(r: &Result<Vec<u8>, String>) -> bool {
        r.as_ref().is_ok_and(|b| holds(b, LOCATION) || holds(b, b"shot at"))
    }

    fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        [&[0xFF, marker][..], &((payload.len() + 2) as u16).to_be_bytes(), payload].concat()
    }

    /// An Exif block whose GPS latitude names [`LOCATION`].
    fn exif() -> Vec<u8> {
        let mut t = b"Exif\0\0II\x2A\0\x08\0\0\0\x01\0\x25\x88\x04\0\x01\0\0\0\x1A\0\0\0\0\0\0\0".to_vec();
        t.extend_from_slice(&[1, 0, 2, 0, 2, 0, LOCATION.len() as u8, 0, 0, 0, 44, 0, 0, 0, 0, 0, 0, 0]);
        t.extend_from_slice(LOCATION);
        t
    }

    fn jfif() -> Vec<u8> {
        seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0")
    }

    /// Tables, frame and scan of a one-component picture, through its end.
    fn body() -> Vec<u8> {
        let dht = [&[0x00, 1][..], &[0; 15], &[0]].concat();
        [
            seg(0xDB, &[[0u8].as_slice(), &[1; 64]].concat()),
            seg(0xC0, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]),
            seg(0xC4, &dht),
            seg(0xDA, &[1, 1, 0, 0, 63, 0]),
            vec![0x12, 0x34, 0xFF, 0x00, 0x56, 0xFF, 0xD9],
        ]
        .concat()
    }

    /// A picture with an Exif block and a comment naming a place, and where
    /// their marker bytes sit.
    fn located() -> (Vec<u8>, usize, usize) {
        let head = [vec![0xFF, 0xD8], jfif()].concat();
        let app1 = seg(0xE1, &exif());
        let com = seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat());
        let (at_app1, at_com) = (head.len() + 1, head.len() + app1.len() + 1);
        ([head, app1, com, body()].concat(), at_app1, at_com)
    }

    /// One damaged byte in the Exif or comment marker, to any value, never
    /// lets the block out: libjpeg's reserved and extension kinds refuse, a
    /// kind a decoder reads must have its own length and shape.
    #[test]
    fn a_damaged_exif_or_comment_marker_never_keeps_its_block() {
        let (d, at_app1, at_com) = located();
        assert!(!leaks(&strip_for_send("jpg", d.clone())), "precondition: the whole picture cleans");
        for at in [at_app1 - 1, at_app1, at_com - 1, at_com] {
            for v in 0..=255u8 {
                let mut bad = d.clone();
                bad[at] = v;
                for ext in ["jpg", "bin"] {
                    let out = strip_for_send(ext, bad.clone());
                    assert!(!leaks(&out), "byte {at} set to 0x{v:02X} under .{ext} keeps the place");
                }
            }
        }
    }

    /// A segment of a kind no decoder reads (reserved, hierarchical, JPEG
    /// extensions, a stray 0x00) refuses the picture.
    #[test]
    fn a_reserved_or_extension_marker_refuses_the_picture() {
        let kinds = (0x00..=0xBFu8).filter(|m| *m != 0x01).chain([0xC8, 0xD8, 0xDE, 0xDF]).chain(0xF0..=0xFD);
        for m in kinds {
            let d = [vec![0xFF, 0xD8], jfif(), seg(m, b"held block"), body()].concat();
            assert!(strip_for_send("jpg", d).is_err(), "marker 0x{m:02X} is sent");
        }
    }

    /// Every kind a decoder reads, in the shapes encoders write, leaves as it
    /// came; application blocks that are not JFIF, ICC or Adobe go.
    #[test]
    fn a_well_formed_picture_keeps_every_block_a_decoder_reads() {
        let icc = [seg(0xE2, b"ICC_PROFILE\0\x01\x02\0\0\0\x0APR"), seg(0xE2, b"ICC_PROFILE\0\x02\x02OF00")].concat();
        let adobe = seg(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let dqt = seg(0xDB, &[[0x00u8].as_slice(), &[1; 64], &[0x11], &[0; 128]].concat());
        let dht = seg(0xC4, &[&[0x00, 0, 2][..], &[0; 14], &[3, 4], &[0x13, 1], &[0; 15], &[9]].concat());
        let dac = seg(0xCC, &[0x00, 0x10, 0x10, 5]);
        let frame = |kind: u8| seg(kind, &[8, 0, 8, 0, 8, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        let dri = seg(0xDD, &[0, 4]);
        let scan = seg(0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
        let data = vec![0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56, 0xFF, 0xD1, 0x78];
        let pass2 = seg(0xDA, &[1, 1, 0x00, 1, 63, 0x10]);
        let dnl = seg(0xDC, &[0, 8]);
        for kind in [0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF] {
            let kept = [
                [vec![0xFF, 0xD8], jfif(), icc.clone(), adobe.clone(), dqt.clone(), frame(kind), dht.clone(), dac.clone(), dri.clone()].concat(),
                [scan.clone(), data.clone(), dnl.clone(), pass2.clone(), data.clone(), vec![0xFF, 0xD9]].concat(),
            ];
            let dropped = [seg(0xE1, &exif()), seg(0xE0, b"Kodak\0held"), seg(0xE0, b"JFXX\0\x10held"), seg(0xEE, b"Other held"), seg(0xED, b"Photoshop 3.0\0held")];
            let d = [kept[0].clone(), dropped.concat(), kept[1].clone()].concat();
            assert_eq!(strip_for_send("jpg", d).unwrap(), kept.concat(), "frame 0x{kind:02X}");
        }
        // A Motion JPEG frame's field layout.
        let avi = [vec![0xFF, 0xD8], seg(0xE0, b"AVI1\0\0\0\0\0\0\0\0\0\0"), body()].concat();
        assert_eq!(strip_for_send("jpg", avi.clone()).unwrap(), avi);
    }

    /// A kept kind holding more (or less) than its own fields say refuses the
    /// picture: it may be a metadata block whose marker was damaged.
    #[test]
    fn a_block_unlike_its_own_fields_refuses_the_picture() {
        let dht = [&[0x00, 1][..], &[0; 15], &[0]].concat();
        let bad: &[(u8, Vec<u8>)] = &[
            (0xC0, vec![8, 0, 8, 0, 8, 1, 1, 0x11, 0, 0]),
            (0xC2, vec![8, 0, 8, 0, 8, 0]),
            (0xDA, vec![1, 1, 0, 0, 63, 0, 0]),
            (0xDA, vec![5, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 0, 63, 0]),
            (0xDD, vec![0, 4, 0]),
            (0xDC, vec![0]),
            (0xCC, vec![0x00, 0x10, 0x10]),
            (0xCC, vec![0x20, 0x10]),
            (0xCC, vec![0x00, 0x12]),
            (0xCC, vec![0x10, 0]),
            (0xDB, [[0u8].as_slice(), &[1; 64], &[0]].concat()),
            (0xDB, [[0x10u8].as_slice(), &[1; 64]].concat()),
            (0xDB, [[0x04u8].as_slice(), &[1; 64]].concat()),
            (0xDB, [[0x20u8].as_slice(), &[1; 64]].concat()),
            (0xC4, [dht.as_slice(), &[0]].concat()),
            (0xC4, [&[0x04, 1][..], &[0; 15], &[0]].concat()),
            (0xC4, [&[0x00][..], &[0xFF; 16], &[0; 16 * 255]].concat()),
        ];
        for (kind, payload) in bad {
            let d = [vec![0xFF, 0xD8], jfif(), seg(*kind, payload), body()].concat();
            assert!(strip_for_send("jpg", d).is_err(), "0x{kind:02X} {payload:02X?} is sent");
        }
    }

    /// A picture start inside a picture is an error, never a block: a picture
    /// with no end followed by one whose end lands where the start's "length"
    /// points kept that picture's comment and Exif.
    #[test]
    fn a_picture_start_inside_a_picture_refuses_it() {
        let d = [vec![0xFF, 0xD8], jfif(), vec![0xFF, 0xD8, 0, 4, 0xAA, 0xBB], body()].concat();
        assert!(strip_for_send("jpg", d).is_err());
        let head = [vec![0xFF, 0xD8], seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat()), seg(0xE1, &exif())].concat();
        let mut rest = body();
        let pad = 0x10000 - head.len() - (rest.len() - 2);
        rest.splice(rest.len() - 2..rest.len() - 2, std::iter::repeat_n(0x11, pad));
        let later = [head, rest].concat();
        assert_eq!(&later[0x10000..], &[0xFF, 0xD9]);
        let first = [vec![0xFF, 0xD8], jfif(), body()].concat();
        let d = [&first[..first.len() - 2], &later].concat();
        for ext in ["jpg", "mjpeg", "bin"] {
            assert!(!leaks(&strip_for_send(ext, d.clone())), ".{ext} keeps the later picture's place");
        }
    }

    /// A kept application block leaves as long as its own fields say: a
    /// damaged length that swallows the Exif or comment after it carries
    /// neither out, and an ICC set that does not add up refuses.
    #[test]
    fn a_damaged_length_never_lets_a_kept_block_carry_metadata() {
        let head = [vec![0xFF, 0xD8], jfif()].concat();
        let mut ex = exif();
        ex.resize(252, 0);
        let d = [head.clone(), seg(0xE1, &ex), body()].concat();
        let mut bad = d.clone();
        bad[4] = 0x01;
        assert!(!leaks(&strip_for_send("jpg", bad)), "JFIF length 0x0010 -> 0x0110");
        let (app1, com) = (seg(0xE1, &exif()), seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat()));
        let d = [head.clone(), app1.clone(), com.clone(), body()].concat();
        let mut bad = d.clone();
        bad[5] = (16 + app1.len() + com.len()) as u8;
        assert!(!leaks(&strip_for_send("jpg", bad)), "JFIF length low byte");
        let mut bad = [head.clone(), com.clone(), body()].concat();
        bad[5] = (16 + com.len()) as u8;
        assert!(!leaks(&strip_for_send("jpg", bad)), "JFIF length over a comment alone");
        let adobe = seg(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let d = [head.clone(), adobe, com.clone(), body()].concat();
        let mut bad = d.clone();
        bad[head.len() + 3] = (14 + com.len()) as u8;
        assert!(!leaks(&strip_for_send("jpg", bad)), "Adobe length");
        let avi = seg(0xE0, b"AVI1\0\0\0\0\0\0\0\0\0\0");
        let mut bad = [vec![0xFF, 0xD8], avi, com.clone(), body()].concat();
        bad[5] = (16 + com.len()) as u8;
        assert!(!leaks(&strip_for_send("mjpeg", bad)), "AVI1 length");
        let icc = seg(0xE2, b"ICC_PROFILE\0\x01\x01\0\0\0\x0APROF00");
        let d = [head.clone(), icc.clone(), com.clone(), body()].concat();
        assert!(strip_for_send("jpg", d.clone()).is_ok_and(|o| holds(&o, &icc)), "a whole profile stays");
        let mut bad = d.clone();
        bad[head.len() + 3] = (icc.len() - 2 + com.len()) as u8;
        assert!(strip_for_send("jpg", bad).is_err(), "ICC length");
        let half = seg(0xE2, b"ICC_PROFILE\0\x01\x02\0\0\0\x0APR");
        assert!(strip_for_send("jpg", [head.clone(), half, body()].concat()).is_err(), "half a profile");
    }

    /// What encoders put past a kept block's fields is cut, never refused:
    /// Apple's `AMPF` stays, Photoshop's padded Adobe block keeps its twelve
    /// bytes, a JFXX thumbnail goes; metadata inside a kept block refuses.
    #[test]
    fn kept_blocks_leave_as_their_fields_define() {
        let apple = [vec![0xFF, 0xD8], seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0AMPF"), body()].concat();
        assert_eq!(strip_for_send("jpg", apple.clone()).unwrap(), apple);
        let padded = seg(0xEE, &[b"Adobe\0\x64\0\0\0\0\x01".as_slice(), b"\x03\0\x15\x04\x03\x06\n\r", &[0; 16]].concat());
        let d = [vec![0xFF, 0xD8], jfif(), padded, body()].concat();
        let want = [vec![0xFF, 0xD8], jfif(), seg(0xEE, b"Adobe\0\x64\0\0\0\0\x01"), body()].concat();
        assert_eq!(strip_for_send("jpg", d).unwrap(), want);
        // A thumbnail it claims and does not hold: the block stays as it is.
        let short = [vec![0xFF, 0xD8], seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\x02\x01\x10"), body()].concat();
        assert_eq!(strip_for_send("jpg", short.clone()).unwrap(), short);
        let thumb = seg(0xE0, &[b"JFIF\0\x01\x01\0\0\x01\0\x01\x02\x01".as_slice(), b"Exif\0\0"].concat());
        assert!(strip_for_send("jpg", [vec![0xFF, 0xD8], thumb, body()].concat()).is_err(), "Exif in a thumbnail");
        let icc = seg(0xE2, &[b"ICC_PROFILE\0\x01\x01\0\0\0\x24".as_slice(), b"http://ns.adobe.com/xap/1.0/"].concat());
        assert!(strip_for_send("jpg", [vec![0xFF, 0xD8], icc, body()].concat()).is_err(), "XMP in a profile");
    }

    /// A later picture of a stream with a damaged comment marker keeps
    /// nothing of the comment: its walk fails and refuses the stream.
    #[test]
    fn a_later_picture_with_a_damaged_comment_marker_keeps_no_metadata() {
        let first = [vec![0xFF, 0xD8], jfif(), body()].concat();
        let mut later = [vec![0xFF, 0xD8], jfif(), seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat()), body()].concat();
        let at = 2 + jfif().len() + 1;
        for v in [0x00u8, 0x61, 0x7F, 0xF7, 0xC8] {
            later[at] = v;
            for ext in ["mjpeg", "jpg", "bin"] {
                assert!(!leaks(&strip_for_send(ext, [first.clone(), later.clone()].concat())), "0x{v:02X} .{ext}");
            }
        }
    }

    /// A camera JPEG whose first marker byte is damaged is still told as a
    /// JPEG by its payload, under any name, and refused, never sent as it is.
    #[test]
    fn a_damaged_first_marker_is_still_a_jpeg_under_any_name() {
        let d = [vec![0xFF, 0xD8], seg(0xE1, &exif()), seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat()), body()].concat();
        for at in [2, 3] {
            for v in 0..=255u8 {
                let mut bad = d.clone();
                bad[at] = v;
                for ext in ["jpg", "jfif", "jpe", "jif", "pjpeg", "pjp", "bin", ""] {
                    assert!(!leaks(&strip_for_send(ext, bad.clone())), "byte {at} set to 0x{v:02X} under .{ext}");
                }
            }
        }
        // Tables first, no payload to tell it by: every JPEG name refuses it.
        let mut tables_first = [vec![0xFF, 0xD8], body()].concat();
        tables_first.splice(2 + 4 + 65..2 + 4 + 65, seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat()));
        tables_first[3] = 0x7F;
        for ext in ["jpg", "jfif", "jpe", "jif", "pjpeg", "pjp"] {
            assert!(strip_for_send(ext, tables_first.clone()).is_err(), ".{ext}");
        }
    }

    /// A picture whose end was damaged runs on as scan data; a trailer past
    /// it (Samsung's capture data, a motion photo's clip, Exif) refuses it.
    #[test]
    fn a_picture_without_its_end_keeps_no_trailer() {
        let pic = [vec![0xFF, 0xD8], jfif(), body()].concat();
        let n = pic.len();
        for trailer in [&b"SEFH\0\0\0\0MCC_Data shot at "[..], b"\0\0\0\x18ftypisom shot at ", b"\0\0Exif\0\0MM shot at "] {
            for end in [0xD0, 0x00] {
                let mut d = pic.clone();
                d[n - 1] = end;
                d.extend_from_slice(trailer);
                d.extend_from_slice(LOCATION);
                for ext in ["jpg", "mjpeg"] {
                    assert!(!leaks(&strip_for_send(ext, d.clone())), "{:?} after FF {end:02X} .{ext}", String::from_utf8_lossy(&trailer[..8]));
                }
                let stream = [pic.clone(), d.clone()].concat();
                assert!(!leaks(&strip_for_send("mjpeg", stream)), "as a later frame");
            }
        }
        // A picture cut short with nothing after it still leaves.
        assert!(strip_for_send("jpg", pic[..n - 4].to_vec()).is_ok());
    }

    /// A Motion JPEG frame without its end keeps every frame after it.
    #[test]
    fn a_frame_without_its_end_keeps_the_frames_after_it() {
        let pic = [vec![0xFF, 0xD8], jfif(), body()].concat();
        let commented = [vec![0xFF, 0xD8], jfif(), seg(0xFE, &[b"shot at ".as_slice(), LOCATION].concat()), body()].concat();
        let d = [pic.clone(), pic[..pic.len() - 2].to_vec(), commented, pic.clone()].concat();
        let out = strip_for_send("mjpeg", d).expect("a stream");
        assert!(!leaks(&Ok(out.clone())));
        assert_eq!(out, [pic.clone(), pic[..pic.len() - 2].to_vec(), pic.clone(), pic].concat());
    }

    // hol289-tiff
    /// A JPEG a TIFF keeps is judged by the same rule: its damaged Exif
    /// marker or a table unlike its fields refuses the file.
    #[test]
    fn a_jpeg_inside_a_tiff_with_a_damaged_marker_is_refused() {
        let (tiff, placed) = super::hol277::tiff_with_jpeg(0);
        let at = placed[0].0;
        let app1 = at + tiff[at..].windows(2).position(|w| w == [0xFF, 0xE1]).expect("its Exif") + 1;
        let dqt = at + tiff[at..].windows(2).position(|w| w == [0xFF, 0xDB]).expect("its tables") + 4;
        for (pos, v) in [(app1, 0x7F), (app1, 0x61), (app1, 0xF7), (app1, 0xC8), (app1, 0x00), (dqt, 0x11)] {
            let mut bad = tiff.clone();
            bad[pos] = v;
            let out = strip_for_send("tif", bad);
            assert!(out.is_err(), "byte {pos} set to 0x{v:02X} is sent");
        }
        // Its JFIF block's length damaged to swallow the Exif after it: the
        // bytes past the JFIF fields are zeroed with the rest.
        let jfif_len = at + 5;
        assert_eq!(&tiff[jfif_len - 3..jfif_len + 1], &[0xFF, 0xE0, 0, 16]);
        let swallow = app1 - 1 - (at + 4) + 2 + u16::from_be_bytes([tiff[app1 + 1], tiff[app1 + 2]]) as usize;
        let mut bad = tiff.clone();
        bad[jfif_len - 1..jfif_len + 1].copy_from_slice(&(swallow as u16).to_be_bytes());
        let out = strip_for_send("tif", bad).expect("cleans");
        assert!(!holds(&out, LOCATION), "the swallowed Exif leaves");
        // An ICC chunk whose length runs over the tables after it refuses.
        let icc = at + tiff[at..].windows(2).position(|w| w == [0xFF, 0xE2]).expect("its profile") + 3;
        assert_eq!(&tiff[icc + 25..icc + 27], &[0xFF, 0xDB]);
        let mut bad = tiff.clone();
        bad[icc] += 69;
        assert!(strip_for_send("tif", bad).is_err(), "a profile that does not add up");
    }
}

#[cfg(test)]
mod sound_dates {
    //! A movie of sound loses the times in its movie, track and media headers
    //! (`mvhd`, `tkhd`, `mdhd`) as a video does: a recorder writes the
    //! recording's date there (S9 fleet, J9).
    use super::fixtures::{
        bx, date_boxes, freed, full, header_times, mp4_with_location, put_in, sound_with_tags, sound_with_user_data, undated, DAY, LOCATION,
        SONG_TITLE, STAMP,
    };
    use super::hol277::holds;
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/image_check_fixtures").join(name)).expect("fixture")
    }

    /// `d` with the first header of `kind` replaced by `with`, every box
    /// holding it (`moov`, `trak`, `mdia`: the first of each) resized.
    fn swap_first(d: &[u8], kind: &[u8; 4], with: &[u8]) -> Vec<u8> {
        let size = |d: &[u8], at: usize| u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        let at = d.windows(4).position(|w| w == kind).expect("box") - 4;
        let len = size(d, at);
        let mut out = [&d[..at], with, &d[at + len..]].concat();
        for holder in [b"moov", b"trak", b"mdia"] {
            let h = d.windows(4).position(|w| w == holder).expect("holder") - 4;
            if h < at && at < h + size(d, h) {
                let grown = size(d, h) + with.len() - len;
                out[h..h + 4].copy_from_slice(&(grown as u32).to_be_bytes());
            }
        }
        out
    }

    /// A recording loses every header time, a version 1 header's 64-bit ones
    /// too, and nothing else: its tags, cover and samples stay byte for byte.
    #[test]
    fn a_recording_loses_its_header_times_and_keeps_its_tags() {
        for brand in [b"M4A ", b"M4B ", b"isom", b"mp42", b"qt  "] {
            let song = sound_with_tags(brand, false);
            assert!(holds(&song, &STAMP), "premise: dated");
            for name in ["m4a", "m4b", "3ga", "aac", "bin", ""] {
                assert_eq!(strip_for_send(name, song.clone()), Ok(undated(&song)), "{brand:?} .{name}");
            }
            let out = strip_for_send("m4a", sound_with_tags(brand, true)).expect("cleans");
            assert!(!holds(&out, &STAMP) && !holds(&out, LOCATION), "{brand:?}: the date and the place go");
            assert!(holds(&out, SONG_TITLE) && holds(&out, b"COVER") && holds(&out, b"AAC-FRAME-BYTES"), "{brand:?}");
        }
        // A version 1 movie header: 64-bit times, the timescale after them kept.
        let v1 = full(b"mvhd", 1, &[&[0x11; 8][..], &[0x22; 8], &[0, 0, 0x03, 0xE8], &[0, 0, 0, 0, 0, 0, 0x03, 0xE8], &[0; 80]].concat());
        let song = sound_with_tags(b"M4A ", false);
        let old = song.windows(4).position(|w| w == b"mvhd").unwrap() - 4;
        let moov = song.windows(4).position(|w| w == b"moov").unwrap() - 4;
        let old_len = u32::from_be_bytes(song[old..old + 4].try_into().unwrap()) as usize;
        let mut wide = [&song[..old], &v1, &song[old + old_len..]].concat();
        let moov_len = u32::from_be_bytes(wide[moov..moov + 4].try_into().unwrap()) as usize + v1.len() - old_len;
        wide[moov..moov + 4].copy_from_slice(&(moov_len as u32).to_be_bytes());
        let out = strip_for_send("m4a", wide.clone()).expect("cleans");
        assert!(!holds(&out, &[0x11; 8]) && !holds(&out, &[0x22; 8]), "both 64-bit times go");
        assert_eq!(out, undated(&wide));
        // A real ffmpeg recording dated 2026-06-01 12:00 UTC in all three headers.
        let real = fixture("sound_dated.m4a");
        let times = header_times(&real);
        assert!(times.len() == 3 && times.iter().all(|r| real[r.clone()].iter().any(|b| *b != 0)), "premise: dated");
        for name in ["m4a", "bin", "3ga"] {
            let out = strip_for_send(name, real.clone()).expect("cleans");
            assert_eq!(out, undated(&real), ".{name}");
            assert!(holds(&out, SONG_TITLE), ".{name}: its title stays");
        }
    }

    /// A recording cut short in its samples still leaves, without its times;
    /// one naming a place is still refused.
    #[test]
    fn a_recording_cut_short_loses_its_times_and_still_leaves() {
        let song = sound_with_tags(b"M4A ", false);
        let cut = song[..song.len() - 5].to_vec();
        assert_eq!(strip_for_send("m4a", cut.clone()), Ok(undated(&cut)));
        let located = sound_with_tags(b"M4A ", true);
        assert!(strip_for_send("m4a", located[..located.len() - 5].to_vec()).is_err());
    }

    /// A header too short to hold its times refuses a recording as it refuses
    /// a video: the walk cannot say the date is gone.
    #[test]
    fn a_header_too_short_for_its_times_refuses_the_recording() {
        let song = sound_with_tags(b"M4A ", false);
        for kind in [b"mvhd", b"tkhd", b"mdhd"] {
            for (version, held) in [(0u8, 7), (1, 15)] {
                let bad = swap_first(&song, kind, &full(kind, version, &vec![0x33; held]));
                for name in ["m4a", "bin", "mp4"] {
                    assert!(strip_for_send(name, bad.clone()).is_err(), "{kind:?} v{version} .{name}");
                }
                // Long enough, it is cleaned.
                let fits = swap_first(&song, kind, &full(kind, version, &vec![0x33; held + 1]));
                assert!(strip_for_send("m4a", fits).is_ok_and(|b| !holds(&b, &[0x33; 8])), "{kind:?} v{version} fits");
            }
        }
    }

    /// `d` with the first box of `kind` freed and every header time zeroed.
    fn without(d: &[u8], kind: &[u8; 4]) -> Vec<u8> {
        let mut out = undated(d);
        let at = d.windows(4).position(|w| w == kind).expect("box") - 4;
        let end = at + u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        out[at..end].copy_from_slice(&freed(&d[at..end]));
        out
    }

    /// Real recordings: the `date` Apple's export writes for a creation date,
    /// ffmpeg's QuickTime `©day` and 3GPP `yrrc` and the dates of a key list go
    /// (review F1), and nothing else but the header times.
    #[test]
    fn a_real_recording_loses_the_dates_in_its_user_data() {
        for (file, kind) in [("sound_apple_date.m4a", b"date"), ("sound_qt_day.m4a", b"\xA9day"), ("sound_3gpp_yrrc.3ga", b"yrrc")] {
            let real = fixture(file);
            for name in ["m4a", "3ga", "bin"] {
                assert_eq!(strip_for_send(name, real.clone()), Ok(without(&real, kind)), "{file} .{name}");
            }
        }
        let real = fixture("sound_mdta_dates.m4a");
        let out = strip_for_send("m4a", real.clone()).expect("cleans");
        assert_eq!(real.windows(DAY.len()).filter(|w| *w == DAY).count(), 3, "premise: three dated keys");
        assert!(!holds(&out, DAY) && holds(&out, SONG_TITLE) && holds(&out, b"mdtatitle"));
        for key in [&b"mdtadate"[..], b"creation_time", b"creationdate"] {
            assert!(holds(&real, key) && !holds(&out, key), "{}", String::from_utf8_lossy(key));
        }
    }

    /// Every date box goes at every level the walk reads, sizes kept, nothing
    /// else touched; a recording cut short still leaves, without them.
    #[test]
    fn a_recording_loses_every_date_box_and_nothing_else() {
        let song = sound_with_user_data();
        for (what, date, places) in date_boxes() {
            for path in places {
                let dated = put_in(&song, &path, &date);
                assert_eq!(strip_for_send("m4a", dated), Ok(undated(&put_in(&song, &path, &freed(&date)))), "{what} in {path:?}");
            }
        }
        let song = sound_with_tags(b"M4A ", false);
        for (what, date, places) in date_boxes() {
            let Some(path) = places.iter().find(|p| p.first() == Some(&b"moov")) else { continue };
            let cut = |b: &[u8]| {
                let d = put_in(&song, path, b);
                d[..d.len() - 5].to_vec()
            };
            assert_eq!(strip_for_send("m4a", cut(&date)), Ok(undated(&cut(&freed(&date)))), "{what}, cut short");
        }
    }

    /// A `uuid` box that is no XMP packet stays with a sound: Smooth
    /// Streaming's (PIFF) keeps the licence a player needs there.
    #[test]
    fn a_recording_keeps_a_uuid_box_that_is_no_xmp() {
        let mut piff = vec![0xD0, 0x8A, 0x4F, 0x18, 0x10, 0xF3, 0x4A, 0x82, 0xB6, 0xC8, 0x32, 0xD8, 0xAB, 0xA1, 0x83, 0xD3];
        piff.extend(b"\0\0\0\0LICENCE");
        let song = sound_with_tags(b"M4A ", false);
        for path in [&[][..], &[b"moov"], &[b"moov", b"trak"]] {
            let d = put_in(&song, path, &bx(b"uuid", &piff));
            assert_eq!(strip_for_send("m4a", d.clone()), Ok(undated(&d)), "{path:?}");
        }
    }

    /// A key list loses the keys that name a date, in any letter case, and
    /// keeps the ones that only look like one.
    #[test]
    fn a_key_list_loses_every_date_key() {
        let hdlr = full(b"hdlr", 0, &[&[0u8; 4][..], b"mdta", &[0; 13]].concat());
        let out = |name: &[u8]| {
            let keys = full(b"keys", 0, &[&[0, 0, 0, 1][..], &bx(b"mdta", name)].concat());
            let value = bx(&1u32.to_be_bytes(), &bx(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], DAY].concat()));
            let meta = full(b"meta", 0, &[hdlr.clone(), keys, bx(b"ilst", &value)].concat());
            strip_for_send("m4a", put_in(&sound_with_tags(b"M4A ", false), &[b"moov"], &meta)).expect("cleans")
        };
        let gone = ["creation_time", "date", "DATE", "creationdate", "com.apple.quicktime.creationdate", "com.example.a.recorder.creationDate"];
        for name in gone {
            let out = out(name.as_bytes());
            assert!(!holds(&out, DAY) && !holds(&out, name.as_bytes()), "{name}");
        }
        for name in ["update", "date_format", "creation_times", "com.apple.quicktime.year", "reationdate", "x"] {
            let out = out(name.as_bytes());
            assert!(holds(&out, DAY) && holds(&out, name.as_bytes()), "{name}");
        }
    }

    /// A song's iTunes tags, its year (`©day` in `ilst`) included, are the
    /// song's: a real ffmpeg M4A changes in its header times alone.
    #[test]
    fn a_songs_tags_and_year_stay_byte_for_byte() {
        let song = fixture("sound_song_tags.m4a");
        for tag in [SONG_TITLE, b"THE-ARTIST", b"THE-ALBUM", b"\xA9day", b"1994", b"\x89PNG"] {
            assert!(holds(&song, tag), "premise: tagged");
        }
        for name in ["m4a", "m4b", "bin"] {
            assert_eq!(strip_for_send(name, song.clone()), Ok(undated(&song)), ".{name}");
        }
    }

    /// A producer's wall clock (`prft`) before each fragment goes from sound
    /// and video alike, every byte keeping its place (review F2).
    #[test]
    fn a_fragmented_file_loses_its_wall_clock() {
        let files = [("sound_prft.m4a", "m4a", 3), ("sound_prft.m4a", "bin", 3), ("sound_prft.m4a", "mp4", 3), ("video_prft.mp4", "mp4", 1), ("video_prft.mp4", "m4a", 1)];
        for (file, name, left) in files {
            let real = fixture(file);
            let clocks: Vec<usize> = real.windows(4).enumerate().filter(|(_, w)| w == b"prft").map(|(i, _)| i - 4).collect();
            assert_eq!(clocks.len(), left, "premise: {file}");
            let out = strip_for_send(name, real.clone()).expect("cleans");
            assert_eq!(out.len(), real.len());
            for at in &clocks {
                assert_eq!(out[*at..at + 32], freed(&real[*at..at + 32]), "{file} .{name}");
            }
            let first = clocks[0];
            let mut want = real.clone();
            for at in &clocks {
                want[*at..at + 32].copy_from_slice(&freed(&real[*at..at + 32]));
            }
            assert_eq!(out[first..], want[first..], "{file} .{name}: the fragments stay");
        }
        // Cut short inside its first fragment's samples, it still leaves without the clock.
        let real = fixture("sound_prft.m4a");
        let second = real.windows(4).enumerate().filter(|(_, w)| *w == b"prft").nth(1).expect("prft").0 - 4;
        assert!(strip_for_send("m4a", real[..second - 5].to_vec()).is_ok_and(|b| !holds(&b, b"prft") && holds(&b, SONG_TITLE)));
        let video = [mp4_with_location(), date_boxes().pop().expect("prft").1].concat();
        assert!(!holds(&strip_for_send("mp4", video).expect("cleans"), &[0xEE; 8]));
    }
}
