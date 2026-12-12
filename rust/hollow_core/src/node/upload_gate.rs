//! The gates a picked file passes before it becomes a sticker, an own GIF or an emote.
//!
//! A picked file may be one somebody sent (kept with Save as), so it is treated as
//! stranger bytes: its size is checked before it is read, its header before any
//! decoder runs, and the pure-Rust check of [`super::image_check`] decodes it whole
//! before the transcoder's own decoders (libwebp among them) see it. The re-encode
//! after that is the sanitiser; only its output is stored.

use std::io::Read;

use super::image_check::{Budget, Facts, Format, Refusal};
use super::image_gate::{self, Outcome};

/// Largest source file an upload reads.
pub(crate) const MAX_SOURCE_BYTES: u64 = 25 * 1024 * 1024;
/// Most frames a sticker or GIF source may have.
pub(crate) const MAX_FRAMES: u32 = 300;

/// Frames times held pixels a transcode may hold. The transcoder keeps every frame
/// at its output size, then a smaller copy per rung it tries: 300 frames of 480 x 480
/// held 590 MB at their peak (measured on the Mac mini, the code the iOS Simulator
/// runs), too close to what a phone lets an app keep. 40 million pixels keeps a
/// full-length 16:9 GIF and about 170 frames of a square one. A source the
/// transcoder decodes whole before shrinking counts at its own size
/// ([`UploadKind::holds_source_frames`]).
pub(crate) const MAX_OUTPUT_PIXELS: u64 = 40_000_000;

/// What the upload becomes; names the thing in the sentence a person reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UploadKind {
    Sticker,
    Gif,
    Emote,
}

impl UploadKind {
    /// The longest side the transcoder makes.
    fn output_side(self) -> u32 {
        match self {
            UploadKind::Sticker => 512,
            UploadKind::Gif => 480,
            UploadKind::Emote => 64,
        }
    }

    fn noun(self) -> &'static str {
        match self {
            UploadKind::Sticker => "sticker",
            UploadKind::Gif => "GIF",
            UploadKind::Emote => "emote",
        }
    }

    fn with_article(self) -> &'static str {
        match self {
            UploadKind::Sticker => "a sticker",
            UploadKind::Gif => "a GIF",
            UploadKind::Emote => "an emote",
        }
    }

    /// Whether the transcoder decodes every frame of `format` at the SOURCE size
    /// before it shrinks them: APNG comes back from the shared decoder whole, and the
    /// emote path decodes a GIF the same way. GIF and animated WebP stickers and GIFs
    /// shrink each frame as it is decoded.
    fn holds_source_frames(self, format: Format) -> bool {
        match format {
            Format::Apng => true,
            Format::Gif => self == UploadKind::Emote,
            _ => false,
        }
    }
}

/// Reads a picked file, refusing one over [`MAX_SOURCE_BYTES`] before reading it.
/// The read itself stops one byte past the cap, so a file that grows after the size
/// check is still refused, never read whole.
pub(crate) fn read_source(path: &str, kind: UploadKind) -> Result<Vec<u8>, String> {
    let unreadable = || format!("Hollow can't open that file. Pick another one for your {}.", kind.noun());
    let meta = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !meta.is_file() {
        return Err(unreadable());
    }
    if meta.len() > MAX_SOURCE_BYTES {
        return Err(over_source_cap(kind));
    }
    let file = std::fs::File::open(path).map_err(|_| unreadable())?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(over_source_cap(kind));
    }
    Ok(bytes)
}

fn over_source_cap(kind: UploadKind) -> String {
    format!(
        "That file is over {} MB. Pick one under {} MB for your {}.",
        MAX_SOURCE_BYTES >> 20,
        MAX_SOURCE_BYTES >> 20,
        kind.noun()
    )
}

/// The judgement on picked bytes before any transcoder sees them: the byte cap, the
/// header's format and canvas, then the full pure-Rust decode under
/// [`Budget::UPLOAD`]. An own GIF must move; a sticker may be a still.
pub(crate) fn judge_source(bytes: &[u8], kind: UploadKind) -> Result<Facts, String> {
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(over_source_cap(kind));
    }
    let unreadable = || match kind {
        UploadKind::Gif => "Hollow can't read that file as a GIF. Try a GIF, an animated WebP or an APNG.".to_string(),
        UploadKind::Sticker | UploadKind::Emote => {
            "Hollow can't read that file as a picture. Try a PNG, JPEG, GIF or WebP.".to_string()
        }
    };
    if let Err(why) = super::image_convert::validate_remote_image_header(bytes) {
        return Err(if why.contains("canvas") {
            over_canvas(kind)
        } else {
            unreadable()
        });
    }
    let facts = match image_gate::check_bounded(bytes, Budget::UPLOAD) {
        Outcome::Pass(facts) => facts,
        Outcome::Busy => {
            return Err("Hollow is busy checking other pictures. Try again in a moment.".into());
        }
        Outcome::Refused(why) => {
            return Err(match why {
                Refusal::TooManyFrames => format!(
                    "That {} has more than {MAX_FRAMES} frames. Try a shorter one.",
                    kind.noun()
                ),
                Refusal::OverCanvas { .. } => over_canvas(kind),
                Refusal::TooManyBytes => over_source_cap(kind),
                Refusal::OverTime | Refusal::OverPixelBudget | Refusal::OverMemory => format!(
                    "That {} needs more work than Hollow allows. Try a shorter or smaller one.",
                    kind.noun()
                ),
                _ => unreadable(),
            });
        }
    };
    if kind == UploadKind::Gif && facts.frames < 2 {
        return Err("That picture doesn't move. Add it as a sticker instead.".into());
    }
    if !within_output_budget(&facts, kind) {
        return Err(format!(
            "That {} has too many frames for its size. Try a shorter one, or make it smaller first.",
            kind.noun()
        ));
    }
    Ok(facts)
}

fn over_canvas(kind: UploadKind) -> String {
    format!(
        "That {} is wider or taller than 4096 pixels. Try a smaller one.",
        kind.noun()
    )
}

/// The sentence for a transcoder failure on bytes the check passed.
pub(crate) fn transcode_failed(kind: UploadKind, why: &str) -> String {
    let cap = match kind {
        UploadKind::Gif if why.contains("even after conversion") => Some("2 MB"),
        UploadKind::Sticker if why.contains("even after conversion") => Some("512 KB"),
        UploadKind::Emote if why.contains("256KB") => Some("256 KB"),
        UploadKind::Emote if why.contains("32KB") => Some("32 KB"),
        _ => None,
    };
    if let Some(cap) = cap {
        return format!(
            "That {} stays over {cap} even after converting. Try a shorter or smaller one.",
            kind.noun()
        );
    }
    format!("Hollow couldn't convert that file into {}. Try another one.", kind.with_article())
}

/// Whether the source's frames fit [`MAX_OUTPUT_PIXELS`] at the size the transcoder
/// holds them: the output size, or the source's own where it decodes whole first.
fn within_output_budget(facts: &Facts, kind: UploadKind) -> bool {
    let (w, h) = (facts.width, facts.height);
    let held = if kind.holds_source_frames(facts.format) {
        w.max(1) as u64 * h.max(1) as u64
    } else {
        output_area(w, h, kind.output_side())
    };
    facts.frames as u64 * held <= MAX_OUTPUT_PIXELS
}

/// Pixels of one frame once fitted inside `side` x `side`, the way the transcoder
/// fits it (never upscaled).
fn output_area(w: u32, h: u32, side: u32) -> u64 {
    let (w, h) = (w.max(1) as u64, h.max(1) as u64);
    let longest = w.max(h);
    if longest <= side as u64 {
        return w * h;
    }
    let scale = |v: u64| (v * side as u64 / longest).max(1);
    scale(w) * scale(h)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A GIF whose logical screen is `side` square, holding `frames` one-pixel frames:
    /// a few bytes on disk that decode to full-canvas frames.
    pub(crate) fn sparse_gif(side: u16, frames: u32) -> Vec<u8> {
        let mut g = b"GIF89a".to_vec();
        g.extend_from_slice(&side.to_le_bytes());
        g.extend_from_slice(&side.to_le_bytes());
        g.extend_from_slice(&[0x80, 0, 0]); // global colour table of 2
        g.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        g.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        g.extend_from_slice(b"NETSCAPE2.0");
        g.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        for _ in 0..frames {
            g.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x05, 0x00, 0x00, 0x00]);
            g.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
            g.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00]);
        }
        g.push(0x3B);
        g
    }

    fn fits(format: Format, frames: u32, width: u32, height: u32, kind: UploadKind) -> bool {
        within_output_budget(&Facts { format, width, height, frames }, kind)
    }

    #[test]
    fn the_pixel_budget_counts_frames_at_their_output_size() {
        use Format::{AnimatedWebP, Gif};
        // A full-length 16:9 GIF fits; a full-length square one does not.
        assert!(fits(Gif, 300, 1920, 1080, UploadKind::Gif));
        assert!(!fits(Gif, 300, 480, 480, UploadKind::Gif));
        // A big canvas counts at the size it is shrunk to, never its own.
        assert!(fits(Gif, 170, 4000, 4000, UploadKind::Gif));
        assert!(!fits(Gif, 180, 4000, 4000, UploadKind::Gif));
        assert!(fits(AnimatedWebP, 150, 4000, 4000, UploadKind::Sticker));
        // A small source is never scaled up.
        assert!(fits(Gif, 300, 300, 300, UploadKind::Gif));
        assert!(!fits(Gif, 160, 512, 512, UploadKind::Sticker));
    }

    /// APNG frames come back from the shared decoder at their source size, and the
    /// emote path decodes a GIF whole the same way: both count at that size.
    #[test]
    fn a_source_decoded_whole_counts_at_its_own_size() {
        use Format::{Apng, Gif};
        // 46 frames of 1080p stay under the decoder's 384 MB, and shrunk to 480 they
        // would be 6 M pixels; held at their own size they are 95 M.
        assert!(!fits(Apng, 46, 1920, 1080, UploadKind::Gif));
        assert!(!fits(Apng, 46, 1920, 1080, UploadKind::Sticker));
        assert!(fits(Apng, 19, 1920, 1080, UploadKind::Gif));
        assert!(fits(Gif, 46, 1920, 1080, UploadKind::Gif), "a GIF shrinks as it decodes");
        assert!(!fits(Gif, 46, 1920, 1080, UploadKind::Emote));
        assert!(!fits(Apng, 46, 1920, 1080, UploadKind::Emote));
        assert!(fits(Gif, 300, 64, 64, UploadKind::Emote));
    }

    /// A sparse APNG: one full `w` x `h` default frame, then `frames - 1` one-pixel
    /// frames, a few KB on disk.
    pub(crate) fn sparse_apng(w: u32, h: u32, frames: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.set_animated(frames, 0).unwrap();
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&vec![0u8; (w * h * 4) as usize]).unwrap();
            for i in 1..frames {
                writer.set_frame_dimension(1, 1).unwrap();
                writer.set_frame_position(i % w, 0).unwrap();
                writer.write_image_data(&[255, (i % 256) as u8, 0, 255]).unwrap();
            }
            writer.finish().unwrap();
        }
        out
    }

    #[test]
    fn a_long_1080p_apng_is_refused_before_the_transcode() {
        let apng = sparse_apng(1920, 1080, 46);
        let err = judge_source(&apng, UploadKind::Gif).expect_err("refused");
        assert!(err.contains("too many frames for its size"), "{err}");
        let err = judge_source(&apng, UploadKind::Sticker).expect_err("refused");
        assert!(err.contains("too many frames for its size"), "{err}");
        assert!(judge_source(&sparse_apng(480, 270, 46), UploadKind::Gif).is_ok());
    }

    #[test]
    fn a_still_is_refused_as_a_gif_by_the_check_itself() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(32, 32, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let err = judge_source(&png, UploadKind::Gif).err().unwrap();
        assert!(err.contains("doesn't move"), "{err}");
        assert!(judge_source(&png, UploadKind::Sticker).is_ok(), "a still is a fine sticker");
    }

    #[test]
    fn a_long_large_gif_is_refused_before_the_transcode() {
        let ok = judge_source(&sparse_gif(480, 150), UploadKind::Gif);
        assert!(ok.is_ok(), "{ok:?}");
        let err = judge_source(&sparse_gif(960, 200), UploadKind::Gif).err().unwrap();
        assert!(err.contains("too many frames for its size"), "{err}");
    }
}
