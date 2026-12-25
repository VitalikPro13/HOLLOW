//! Image conversion utilities — WebP encoding for file sharing, avatars, and banners.

use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, ImageFormat};
use std::io::Cursor;

use super::webp_anim;

/// User-configurable image quality tier for the outgoing image pipeline.
///
/// Applies to every user-uploaded image on the file-send path, never to link
/// preview thumbnails: the user did not opt into those uploads, so they stay
/// at `convert_to_webp_preview`'s Q=50 / 400px.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebpQuality {
    /// Lossless WebP, ~20-40% smaller than PNG. For pixel art, screenshots with
    /// tiny text, or diagrams where artifacts would matter.
    Lossless,
    /// Lossy WebP at Q=50. ~95-98% smaller than PNG on photographic content and
    /// visually indistinguishable at render sizes. Default for new installs.
    Balanced,
    /// Lossy WebP at Q=30. Noticeable on gradients, still fine for casual photos;
    /// for very low-bandwidth or quota-constrained situations.
    Small,
}

impl WebpQuality {
    /// Parse from the string stored in `app_settings`. Falls back to
    /// Balanced for any unknown or missing value.
    pub fn from_setting(s: &str) -> Self {
        match s {
            "lossless" => Self::Lossless,
            "small" => Self::Small,
            _ => Self::Balanced,
        }
    }

    /// Serialize for `app_settings` storage.
    pub fn as_setting(&self) -> &'static str {
        match self {
            Self::Lossless => "lossless",
            Self::Balanced => "balanced",
            Self::Small => "small",
        }
    }
}

impl Default for WebpQuality {
    fn default() -> Self {
        Self::Balanced
    }
}

/// Extensions that should be converted to WebP on send.
/// GIFs are excluded to preserve animation frames.
pub fn should_convert_to_webp(ext: &str) -> bool {
    matches!(
        ext.to_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp"
    )
}

/// Strip metadata from a WebP by decoding and re-encoding. Lossless, because the
/// input is already WebP and a second lossy generation would cost fidelity.
pub fn strip_webp_metadata(data: &[u8]) -> Result<Vec<u8>, String> {
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode WebP for metadata strip: {e}"))?;
    let mut buf = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut buf);
    img.write_to(&mut cursor, ImageFormat::WebP)
        .map_err(|e| format!("Failed to re-encode WebP: {e}"))?;
    Ok(buf)
}

/// Strip EXIF and other metadata from a GIF without re-encoding, so animation
/// survives. Rebuilt from the essential blocks only, which is safer than
/// surgically removing individual chunks. A GIF cut inside any block, or one
/// holding more than zero padding past its trailer, is refused, never cut
/// short (HOL-SEC-267, HOL-SEC-283).
pub fn strip_gif_metadata(data: &[u8]) -> Result<Vec<u8>, String> {
    // Everything is copied except Comment and Application Extension blocks;
    // NETSCAPE2.0 is the exception, it carries the animation loop count.

    if !data.starts_with(b"GIF") {
        return Ok(data.to_vec()); // Not a GIF, return as-is.
    }
    // A GIF cut inside its header or colour table is refused like any other
    // cut file: passing it on as it is sent whatever followed (HOL-SEC-304).
    let lsd_end = 13;
    if data.len() < lsd_end {
        return Err("a GIF cut inside its header".into());
    }

    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..lsd_end]);
    let mut i = lsd_end;

    let packed = data[10];
    let has_gct = (packed & 0x80) != 0;
    if has_gct {
        let gct_size = 3 * (1 << ((packed & 0x07) + 1));
        let gct_end = i + gct_size as usize;
        if gct_end > data.len() {
            return Err("a GIF cut inside its colour table".into());
        }
        out.extend_from_slice(&data[i..gct_end]);
        i = gct_end;
    }

    while i < data.len() {
        match data[i] {
            0x3B => {
                // Past the trailer only zero padding is kept: any other bytes
                // refuse the file, which is never cut short (HOL-SEC-283).
                if data[i + 1..].iter().any(|b| *b != 0) {
                    return Err("bytes after the GIF's trailer".into());
                }
                out.extend_from_slice(&data[i..]);
                return Ok(out);
            }
            0x2C => i = copy_gif_image_descriptor(data, i, &mut out).ok_or("a GIF cut inside a picture")?,
            0x21 => i = copy_gif_extension(data, i, &mut out)?,
            _ => return Err("a byte that starts no GIF block".into()),
        }
    }
    // A GIF whose last block is whole but which lacks the trailer byte.
    Ok(out)
}

/// Copy a GIF Image Descriptor block (0x2C) into `out`. Returns the new cursor,
/// or `None` when the data is cut inside it.
fn copy_gif_image_descriptor(data: &[u8], mut i: usize, out: &mut Vec<u8>) -> Option<usize> {
    let descriptor = data.get(i..i + 10)?;
    out.extend_from_slice(descriptor);
    let img_packed = descriptor[9];
    i += 10;
    if (img_packed & 0x80) != 0 {
        let lct_size = 3 * (1usize << ((img_packed & 0x07) + 1));
        out.extend_from_slice(data.get(i..i + lct_size)?);
        i += lct_size;
    }
    // LZW Minimum Code Size byte, then the image's sub-blocks.
    out.push(*data.get(i)?);
    i += 1;
    loop {
        let block_size = *data.get(i)? as usize;
        out.push(data[i]);
        i += 1;
        if block_size == 0 {
            return Some(i);
        }
        out.extend_from_slice(data.get(i..i + block_size)?);
        i += block_size;
    }
}

/// Copy or strip a GIF extension block (0x21) depending on its label. Returns
/// the new cursor; a block cut short refuses the file.
fn copy_gif_extension(data: &[u8], i: usize, out: &mut Vec<u8>) -> Result<usize, String> {
    let label = *data.get(i + 1).ok_or("a GIF cut inside an extension")?;
    match label {
        0xF9 => {
            // Graphic Control Extension — always keep (animation timing).
            // Fixed size: 2 (introducer+label) + 1 (block size=4) + 4 + 1 (terminator) = 8
            let block_end = i + 8;
            out.extend_from_slice(data.get(i..block_end).ok_or("a GIF cut inside an extension")?);
            Ok(block_end)
        }
        0xFF => copy_gif_application_extension(data, i, out),
        0xFE => {
            // Comment Extension — skip entirely.
            skip_gif_sub_blocks(data, i + 2)
        }
        _ => {
            // Unknown extension — keep it (could be essential).
            let end = skip_gif_sub_blocks(data, i + 2)?;
            out.extend_from_slice(kept_gif_block(data, i, end)?);
            Ok(end)
        }
    }
}

/// Application Extension (0xFF) — keep only NETSCAPE2.0 (animation loop).
fn copy_gif_application_extension(data: &[u8], i: usize, out: &mut Vec<u8>) -> Result<usize, String> {
    let app_block_size = *data.get(i + 2).ok_or("a GIF cut inside an extension")? as usize;
    let app_id_end = i + 3 + app_block_size;
    if app_id_end > data.len() {
        return Err("a GIF cut inside an extension".into());
    }

    let is_netscape = app_block_size >= 11
        && &data[i + 3..i + 3 + 8] == b"NETSCAPE";

    let end = skip_gif_sub_blocks(data, app_id_end)?;

    if is_netscape {
        out.extend_from_slice(kept_gif_block(data, i, end)?);
    }
    // Otherwise: skip (strips EXIF, XMP, ICC, etc.)
    Ok(end)
}

/// A block the strip keeps, from its introducer to past its sub-blocks. One
/// whose sub-blocks claim more bytes than the file has is refused: copying
/// what is there would send a block cut short (HOL-SEC-267).
fn kept_gif_block(data: &[u8], start: usize, end: usize) -> Result<&[u8], String> {
    data.get(start..end).ok_or_else(|| "a GIF block runs past the end of the file".to_string())
}

/// The position just past the 0x00 terminator of the GIF data sub-blocks at
/// `i`; a run the file cuts before its terminator is refused, since what was
/// skipped would otherwise end the copy early (HOL-SEC-283).
fn skip_gif_sub_blocks(data: &[u8], mut i: usize) -> Result<usize, String> {
    loop {
        let sb = *data.get(i).ok_or("a GIF block runs past the end of the file")? as usize;
        i += 1;
        if sb == 0 {
            return Ok(i);
        }
        i += sb;
    }
}

/// Convert ANY animated source (GIF, APNG, animated WebP) to animated WebP at
/// the given quality tier; returns `(webp_bytes, width, height)`.
///
/// One decoder for all three shapes, so call sites can decide from BYTES rather
/// than from the file extension. Every tier converts: even lossless WebP beats
/// GIF's LZW.
pub fn convert_animation_to_webp(
    data: &[u8],
    quality: WebpQuality,
) -> Result<(Vec<u8>, u32, u32), String> {
    let timed = decode_animation_frames(data)?;
    let (w, h) = (timed[0].0.width(), timed[0].0.height());
    if w == 0 || h == 0 {
        return Err("Animation has zero dimensions".into());
    }

    // The file-send pipeline carries arbitrary content, so it keeps libwebp's
    // general tuning rather than the art preset.
    let params = match quality {
        // Lossless effort 60: past that the returns are tiny and the wait is not.
        WebpQuality::Lossless => webp_anim::AnimParams::lossless(60.0),
        WebpQuality::Balanced => webp_anim::AnimParams::plain(50.0),
        WebpQuality::Small => webp_anim::AnimParams::plain(30.0),
    };

    let (nw, nh) = send_anim_dims(w, h, timed.len())?;
    let timed = if (nw, nh) == (w, h) { timed } else { crop_resize_frames(&timed, (0, 0, w, h), nw, nh) };
    let webp_data = webp_anim::encode_animation(&timed, (nw, nh), &params)?;
    Ok((webp_data, nw, nh))
}

/// Decode ceiling for a photo WE send: our own file, so far above the receive rule,
/// and the result is scaled down to [`send_dims`] before it leaves.
const SEND_DECODE_ALLOC_BYTES: u64 = 1024 * 1024 * 1024;

/// The size a still is sent at: inside every bound of a receiver's check
/// (`image_check::Budget::PEER`: side, pixels, and decode memory counting
/// image-webp's working planes and an alpha channel), with 10% headroom. Never upscales.
pub(crate) fn send_dims(w: u32, h: u32, lossless: bool) -> (u32, u32) {
    let budget = super::image_check::Budget::PEER;
    let per_px = 4 + super::image_check::webp_working_bytes(1, 1, lossless);
    let max_px = budget.max_still_pixels.min(budget.max_alloc * 9 / 10 / per_px) as f64;
    let side = f64::from(budget.max_side.min(16_383));
    let (fw, fh) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let scale = 1f64.min(side / fw).min(side / fh).min((max_px / (fw * fh)).sqrt());
    (((fw * scale).floor() as u32).max(1), ((fh * scale).floor() as u32).max(1))
}

/// The canvas an animation is sent at, by the same rule for animations: side,
/// canvas times frames, and three RGBA canvases at once. Too many frames is an error.
pub(crate) fn send_anim_dims(w: u32, h: u32, frames: usize) -> Result<(u32, u32), String> {
    let budget = super::image_check::Budget::PEER;
    if frames as u64 > u64::from(budget.max_frames) {
        return Err("Animation has too many frames to send".into());
    }
    let frames = frames.max(1) as f64;
    let max_canvas = (budget.max_anim_pixels as f64 * 0.9 / frames).min(budget.max_alloc as f64 * 0.9 / 12.0);
    let side = f64::from(budget.max_anim_side);
    let (fw, fh) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let scale = 1f64.min(side / fw).min(side / fh).min((max_canvas / (fw * fh)).sqrt());
    Ok((((fw * scale).floor() as u32).max(1), ((fh * scale).floor() as u32).max(1)))
}

/// Our own photo decoded and scaled to [`send_dims`], so a receiver can show it.
fn decode_for_send(data: &[u8], lossless: bool) -> Result<image::DynamicImage, String> {
    let img = without_unwinding(|| {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(SEND_DECODE_ALLOC_BYTES);
        reader.limits(limits);
        reader.decode().map_err(|e| e.to_string())
    })
    .map_err(|e| format!("Failed to decode image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    let (sw, sh) = send_dims(w, h, lossless);
    Ok(if (sw, sh) == (w, h) { img } else { img.resize_exact(sw, sh, FilterType::Triangle) })
}

/// Convert image bytes to lossless WebP.
/// Returns (webp_bytes, width, height).
pub fn convert_to_webp_lossless(data: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let img = decode_for_send(data, true)?;

    let width = img.width();
    let height = img.height();

    let mut buf = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut buf);

    img.write_to(&mut cursor, ImageFormat::WebP)
        .map_err(|e| format!("Failed to encode WebP: {e}"))?;

    Ok((buf, width, height))
}

/// Convert image bytes to WebP at the user's quality tier, dimensions preserved;
/// returns `(webp_bytes, width, height)`. THE entry point for the image send
/// pipeline: never call the lossless or preview functions directly.
pub fn convert_to_webp_with_quality(
    data: &[u8],
    quality: WebpQuality,
) -> Result<(Vec<u8>, u32, u32), String> {
    if quality == WebpQuality::Lossless {
        return convert_to_webp_lossless(data);
    }

    let img = decode_for_send(data, false)?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }

    let q_value: f32 = match quality {
        WebpQuality::Balanced => 50.0,
        WebpQuality::Small => 30.0,
        WebpQuality::Lossless => unreachable!(), // handled above
    };

    let rgba = img.to_rgba8();
    let (ew, eh) = (rgba.width(), rgba.height());
    let bytes = encode_lossy_webp_still(rgba.as_raw(), ew, eh, q_value)?;
    Ok((bytes, ew, eh))
}

/// Get image dimensions without converting.
pub fn get_image_dimensions(data: &[u8]) -> Result<(u32, u32), String> {
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode image: {e}"))?;
    Ok((img.width(), img.height()))
}

/// Lossy WebP at Q=50, aspect preserved, longest edge at most `max_dim_px`. For
/// link previews and other small thumbnails where size beats fidelity. Returns
/// `(webp_bytes, width, height)` of what was actually encoded.
pub fn convert_to_webp_preview(data: &[u8], max_dim_px: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }

    let resized = if w.max(h) > max_dim_px {
        let scale = max_dim_px as f32 / w.max(h) as f32;
        let nw = (w as f32 * scale).max(1.0) as u32;
        let nh = (h as f32 * scale).max(1.0) as u32;
        img.resize_exact(nw, nh, FilterType::Lanczos3)
    } else {
        img
    };

    let rgba = resized.to_rgba8();
    let (ew, eh) = (rgba.width(), rgba.height());
    let bytes = encode_lossy_webp_still(rgba.as_raw(), ew, eh, 50.0)?;
    Ok((bytes, ew, eh))
}

/// Encode a single RGBA frame as lossy WebP at the given quality (0-100),
/// straight through libwebp's still encoder.
///
/// The ART preset, because every caller here is user-uploaded artwork rather
/// than photography, and because a picture must not change appearance
/// depending on whether it moves.
fn encode_lossy_webp_still(rgba: &[u8], w: u32, h: u32, quality: f32) -> Result<Vec<u8>, String> {
    webp_anim::encode_still(rgba, w, h, &webp_anim::AnimParams::art(quality))
}

/// Decode an animated source into `(frame, display-duration-ms)` pairs.
///
/// One place decides what "animated" means on the way IN, mirroring
/// [`is_animated_image`] on the way out. Frame delays under 20ms become 100ms,
/// the browser convention, so a 0ms GIF does not play at ticker speed.
pub fn decode_animation_frames(data: &[u8]) -> Result<Vec<(image::RgbaImage, i32)>, String> {
    without_unwinding(|| decode_animation_frames_inner(data))
}

fn decode_animation_frames_inner(data: &[u8]) -> Result<Vec<(image::RgbaImage, i32)>, String> {
    // One frame at a time against a running RGBA budget rather than
    // `collect_frames()`: a compact source can decode to orders of magnitude
    // more than its file size, and this is the only place holding a whole one.
    let mut out: Vec<(image::RgbaImage, i32)> = Vec::new();
    let mut decoded = 0usize;
    for frame in animation_frames(data)? {
        let (buf, ms) = timed_frame(frame)?;
        decoded += buf.width() as usize * buf.height() as usize * 4;
        if decoded > MAX_DECODE_RGBA_BYTES {
            return Err("Animation is too large to decode".into());
        }
        out.push((buf, ms));
    }

    if out.is_empty() {
        return Err("Animation has no frames".into());
    }
    Ok(out)
}

/// One decoded frame as its full-canvas RGBA and display time, with delays
/// under 20ms read as 100ms.
fn timed_frame(frame: image::ImageResult<image::Frame>) -> Result<(image::RgbaImage, i32), String> {
    let frame = frame.map_err(|e| format!("Failed to decode frame: {e}"))?;
    let delay: std::time::Duration = frame.delay().into();
    let ms = i32::try_from(delay.as_millis()).unwrap_or(i32::MAX);
    Ok((frame.into_buffer(), if ms < 20 { 100 } else { ms }))
}

/// The frame iterator for a GIF, animated WebP or APNG; it decodes lazily, so
/// the caller bounds what it holds.
fn animation_frames(data: &[u8]) -> Result<image::Frames<'_>, String> {
    Ok(if data.starts_with(b"GIF8") {
        GifDecoder::new(Cursor::new(data))
            .map_err(|e| format!("Failed to decode GIF: {e}"))?
            .into_frames()
    } else if is_animated_webp(data) {
        image::codecs::webp::WebPDecoder::new(Cursor::new(data))
            .map_err(|e| format!("Failed to decode animated WebP: {e}"))?
            .into_frames()
    } else if data.starts_with(b"\x89PNG") {
        let decoder = image::codecs::png::PngDecoder::new(Cursor::new(data))
            .map_err(|e| format!("Failed to decode PNG: {e}"))?;
        if !decoder.is_apng().map_err(|e| format!("Failed to read PNG: {e}"))? {
            return Err("PNG is not animated".into());
        }
        decoder
            .apng()
            .map_err(|e| format!("Failed to decode APNG: {e}"))?
            .into_frames()
    } else {
        return Err("Not an animated image".into());
    })
}

/// Hard ceiling on the decoded RGBA of ANY animation opened for authoring.
/// Generous: it stops a pathological source (a long screen recording) taking
/// the process down, it does not shape anybody's art. If it ever needs to grow
/// again the real fix is cropping DURING collect, not a bigger number.
const MAX_DECODE_RGBA_BYTES: usize = 384 * 1024 * 1024;

/// Centre-crop every frame to `crop` then resize to `(dw, dh)`.
///
/// Skips the resize when the crop is already the target size, and that is not
/// just a shortcut: resampling flat art manufactures intermediate colours that
/// cost real bytes (measured 64% larger on a 224px source downscaled to 184).
fn crop_resize_frames(
    frames: &[(image::RgbaImage, i32)],
    crop: (u32, u32, u32, u32),
    dw: u32,
    dh: u32,
) -> Vec<(image::RgbaImage, i32)> {
    let (x, y, cw, ch) = crop;
    frames
        .iter()
        .map(|(buf, ms)| {
            let cropped = image::imageops::crop_imm(buf, x, y, cw, ch).to_image();
            let out = if (cw, ch) == (dw, dh) {
                cropped
            } else {
                image::imageops::resize(&cropped, dw, dh, FilterType::Lanczos3)
            };
            (out, *ms)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    /// Whatever size a sender starts from, what it sends fits every bound of a
    /// receiver's check, decode memory included; small images are never upscaled.
    #[test]
    fn a_sent_still_always_fits_the_receivers_budget() {
        let b = super::super::image_check::Budget::PEER;
        for (w, h) in [(12_000, 9_000), (8_064, 6_048), (30_000, 2_000), (16_000, 16_000), (65_000, 900), (100, 100)] {
            for lossless in [false, true] {
                let (sw, sh) = super::send_dims(w, h, lossless);
                let px = u64::from(sw) * u64::from(sh);
                assert!(sw <= 16_383 && sh <= 16_383 && sw <= b.max_side && sh <= b.max_side, "{w}x{h} -> {sw}x{sh}");
                assert!(px <= b.max_still_pixels, "{w}x{h} -> {sw}x{sh}");
                let need = px * 4 + super::super::image_check::webp_working_bytes(sw, sh, lossless);
                assert!(need <= b.max_alloc, "{w}x{h} -> {sw}x{sh} needs {need}");
                assert!(sw <= w && sh <= h, "never upscale");
            }
        }
        assert_eq!(super::send_dims(100, 100, false), (100, 100));
    }

    /// An animation wider than a receiver's canvas side is scaled down before it leaves.
    #[test]
    fn a_wide_animation_is_scaled_to_the_receivers_canvas() {
        let mut gif = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
            for i in 0..2u8 {
                let frame = image::RgbaImage::from_pixel(5_000, 8, image::Rgba([i * 90, 20, 30, 255]));
                enc.encode_frame(image::Frame::new(frame)).unwrap();
            }
        }
        let (webp, w, h) = super::convert_animation_to_webp(&gif, super::WebpQuality::Balanced).unwrap();
        assert!(w <= super::super::image_check::Budget::PEER.max_anim_side && h >= 1, "{w}x{h}");
        assert!(super::super::image_check::check(&webp).is_ok());
    }

    #[test]
    fn a_sent_animation_always_fits_the_receivers_budget() {
        let b = super::super::image_check::Budget::PEER;
        for (w, h, f) in [(6_000, 6_000, 10), (480, 480, 300), (1_920, 1_080, 500), (4_096, 4_096, 1)] {
            let (sw, sh) = super::send_anim_dims(w, h, f).unwrap();
            let canvas = u64::from(sw) * u64::from(sh);
            assert!(sw <= b.max_anim_side && sh <= b.max_anim_side, "{w}x{h}x{f} -> {sw}x{sh}");
            assert!(canvas * f as u64 <= b.max_anim_pixels, "{w}x{h}x{f} -> {sw}x{sh}");
            assert!(canvas * 4 * 3 <= b.max_alloc, "{w}x{h}x{f} -> {sw}x{sh}");
        }
        assert!(super::send_anim_dims(10, 10, b.max_frames as usize + 1).is_err());
    }
    /// Fuzz inputs that panic `image-webp` (see `image_check`): every decode a peer's
    /// bytes reach answers them with a refusal, never an unwind that ends the task.
    #[test]
    fn a_webp_that_panics_the_decoder_is_refused_not_unwound() {
        let inputs: [&[u8]; 8] = [
            include_bytes!("image_check_fixtures/webp_panic_1.webp"),
            include_bytes!("image_check_fixtures/webp_panic_2.webp"),
            include_bytes!("image_check_fixtures/webp_panic_3.webp"),
            include_bytes!("image_check_fixtures/webp_panic_4.webp"),
            include_bytes!("image_check_fixtures/webp_panic_5.webp"),
            include_bytes!("image_check_fixtures/webp_panic_6.webp"),
            include_bytes!("image_check_fixtures/webp_panic_7.webp"),
            include_bytes!("image_check_fixtures/webp_panic_8.webp"),
        ];
        for (i, bytes) in inputs.iter().enumerate() {
            let thumb = std::panic::catch_unwind(|| super::reencode_peer_thumb(bytes, super::PEER_THUMB_MAX_DIM, 75.0));
            assert!(matches!(thumb, Ok(None)), "peer thumb: input {} unwound or passed", i + 1);
            let loaded = std::panic::catch_unwind(|| super::load_bounded(bytes));
            assert!(matches!(loaded, Ok(Err(_))), "load_bounded: input {} unwound or passed", i + 1);
            // A stranger's friend-request card thumb lands here on the event loop.
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            let card = std::panic::catch_unwind(|| super::card_thumb_for_display(&b64));
            assert!(matches!(card, Ok(None)), "card thumb: input {} unwound or passed", i + 1);
            let frames = std::panic::catch_unwind(|| super::decode_animation_frames(bytes));
            assert!(matches!(frames, Ok(Err(_))), "animation frames: input {} unwound or passed", i + 1);
        }
    }

    use super::*;

    fn webp_still(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 7) as u8, (y * 5) as u8, 120, 255]));
        encode_lossy_webp_still(img.as_raw(), w, h, 50.0).unwrap()
    }

    /// C-FILES-04: a peer thumb reaches Dart only as OUR encoder's output.
    #[test]
    fn a_peer_thumb_is_reencoded_or_dropped() {
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::STANDARD;

        let theirs = webp_still(320, 180);
        let (ours, w, h) = peer_thumb_for_display(&engine.encode(&theirs)).expect("a valid thumb survives");
        let ours = engine.decode(ours).unwrap();
        assert_ne!(ours, theirs, "the peer's bytes were handed on as they came");
        assert_eq!((w, h), (320, 180));
        let decoded = load_bounded(&ours).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (320, 180));

        // A real VP8 header over a body cut short.
        let broken = theirs[..48].to_vec();
        let mut huge = b"RIFF\x40\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00".to_vec();
        huge.extend_from_slice(&[0, 0, 0, 0, 0xFF, 0x07, 0, 0xFF, 0x07, 0]);
        let mut png = Vec::new();
        image::DynamicImage::new_rgba8(8, 8)
            .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        let mut padded = theirs.clone();
        padded.resize(PEER_THUMB_MAX_B64_LEN, 0);
        for (what, refused) in [
            ("over the base64 ceiling", engine.encode(&padded)),
            ("undecodable body", engine.encode(&broken)),
            ("over the side ceiling", engine.encode(webp_still(PEER_THUMB_MAX_DIM + 1, 8))),
            ("a 2048 canvas header", engine.encode(&huge)),
            ("not a WebP", engine.encode(&png)),
            ("not base64", "%%%".to_string()),
            ("empty", String::new()),
        ] {
            assert!(peer_thumb_for_display(&refused).is_none(), "{what} reached Dart");
        }
    }

    /// Decision D: our card thumb is a few KB at the card side, and an animated avatar
    /// gives its first frame.
    #[test]
    fn our_card_thumb_is_small_and_shows_the_first_frame() {
        let png_of = |img: &image::RgbaImage| {
            let mut png = Vec::new();
            img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png).unwrap();
            png
        };
        let patterned = image::RgbaImage::from_fn(512, 512, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).wrapping_mul(2_246_822_519);
            image::Rgba([(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, 255])
        });
        let thumb = encode_card_thumb(&png_of(&patterned)).expect("a busy avatar fits the ladder");
        assert!(thumb.len() <= CARD_THUMB_MAX_BYTES, "{} bytes", thumb.len());
        assert_eq!(webp_header_dimensions(&thumb), Some((CARD_THUMB_DIM, CARD_THUMB_DIM)));

        // Noise at the card side, too heavy for the cap at full quality: never sent oversize.
        let mut seed = 0x9E37_79B9u32;
        let noise = image::RgbaImage::from_fn(CARD_THUMB_DIM, CARD_THUMB_DIM, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            image::Rgba([seed as u8, (seed >> 8) as u8, (seed >> 16) as u8, 255])
        });
        let full_quality = encode_lossy_webp_still(noise.as_raw(), CARD_THUMB_DIM, CARD_THUMB_DIM, 100.0).unwrap();
        assert!(full_quality.len() > CARD_THUMB_MAX_BYTES, "precondition: {} bytes", full_quality.len());
        let heavy = encode_card_thumb(&png_of(&noise));
        assert!(heavy.as_ref().is_none_or(|t| t.len() <= CARD_THUMB_MAX_BYTES), "{:?} bytes", heavy.map(|t| t.len()));

        let gif = make_test_gif(64, 64);
        let (anim_webp, ..) = convert_animation_to_webp(&gif, WebpQuality::Balanced).unwrap();
        assert!(is_animated_webp(&anim_webp));
        for (what, avatar) in [("GIF", gif), ("animated WebP", anim_webp)] {
            let thumb = encode_card_thumb(&avatar).unwrap_or_else(|| panic!("{what} gives a thumb"));
            let px = load_bounded(&thumb).unwrap().to_rgba8().get_pixel(48, 48).0;
            assert!(px[0] > 200 && px[2] < 60, "{what}: the first (red) frame, got {px:?}");
        }
        assert!(encode_card_thumb(b"not an image").is_none());
    }

    /// PNG's chunk CRC (IEEE, reflected), so a hand-built header is a header
    /// a real decoder accepts rather than one it rejects for the wrong reason.
    fn png_crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// A structurally valid PNG head DECLARING `w`x`h` 8-bit RGBA with a stub
    /// body: a decoder sizes its allocation from IHDR, which is the whole attack.
    fn png_declaring(w: u32, h: u32) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bpc, RGBA, no interlace
        let mut idat = Vec::with_capacity(4 + 64);
        idat.extend_from_slice(b"IDAT");
        idat.extend_from_slice(&[0u8; 64]);

        let mut out = Vec::new();
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());
        out.extend_from_slice(&64u32.to_be_bytes());
        out.extend_from_slice(&idat);
        out.extend_from_slice(&png_crc32(&idat).to_be_bytes());
        out
    }

    /// PROFILE-1 regression: a header can ask for hundreds of megabytes, and
    /// `load_bounded` refuses at `MAX_DECODE_ALLOC_BYTES` BEFORE the buffer
    /// exists. The fixture is 10000x10000 (381 MiB) on purpose: the image
    /// crate's own default is 512 MiB, so a wilder bomb would be refused with or
    /// without the fix and would prove nothing.
    #[test]
    fn load_bounded_rejects_declared_oversized_png() {
        let bomb = png_declaring(10_000, 10_000);
        assert!(
            bomb.len() < 4096,
            "the whole bomb is a few hundred bytes: {}",
            bomb.len()
        );

        let start = std::time::Instant::now();
        let err = load_bounded(&bomb).expect_err("a 381 MiB canvas must be refused");
        let elapsed = start.elapsed();

        assert!(
            err.contains("Memory limit exceeded"),
            "the refusal has to come from the allocation limit, not from the \
             truncated body (which would mean the canvas was allocated first). got: {err}",
        );
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "the refusal happens before the allocation: took {elapsed:?}",
        );
    }

    /// The bound cannot be so tight that ordinary images stop decoding.
    #[test]
    fn load_bounded_accepts_small_png() {
        let png = make_test_png(64, 48);
        let img = load_bounded(&png).expect("an ordinary PNG still decodes");
        assert_eq!((img.width(), img.height()), (64, 48));

        // A photograph-sized canvas is nowhere near it: 6000x4000 RGBA is 91 MiB.
        let big = png_declaring(6000, 4000);
        let err = load_bounded(&big).expect_err("the stub body cannot decode");
        assert!(
            !err.contains("Memory limit exceeded"),
            "a real camera-sized image must not be refused by the bound: {err}",
        );
    }

    /// Build a tiny solid-color PNG in memory for test input.
    fn make_test_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([128, 64, 200, 255]));
        let mut buf = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut buf);
        img.write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode test png");
        buf
    }

    /// A cut-out source: transparent left half, opaque green right half.
    fn make_cutout_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 0]));
        for y in 0..h {
            for x in (w / 2)..w {
                img.put_pixel(x, y, image::Rgba([40, 200, 90, 255]));
            }
        }
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode test png");
        buf
    }

    /// Alpha of one pixel through the decoder that understands ANMF containers;
    /// `image::load_from_memory` reports 255 for every pixel of one.
    fn alpha_at(webp: &[u8], x: u32, y: u32, w: u32) -> u8 {
        let frame = webp_animation::Decoder::new(webp)
            .expect("decode webp")
            .into_iter()
            .next()
            .expect("at least one frame");
        frame.data()[((y * w + x) * 4 + 3) as usize]
    }

    // ── Avatar frames (issue #54) ─────────────────────────────────────

    /// A frame-shaped source: opaque ring, transparent middle. `hole` is the
    /// transparent square's side as a fraction of the canvas.
    fn make_frame_png(w: u32, h: u32, hole: f32) -> Vec<u8> {
        let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 90, 40, 255]));
        let hw = (w as f32 * hole) as u32;
        let hh = (h as f32 * hole) as u32;
        let (x0, y0) = ((w - hw) / 2, (h - hh) / 2);
        for y in y0..(y0 + hh) {
            for x in x0..(x0 + hw) {
                img.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        let mut buf = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .expect("encode test png");
        buf
    }

    #[test]
    fn avatar_frame_accepts_a_see_through_middle() {
        // A 60% hole comfortably clears the 42% sampled disc.
        let png = make_frame_png(256, 256, 0.6);
        let (webp, animated) = process_avatar_frame(&png).expect("process frame");
        assert!(!animated, "a PNG source is a still frame");
        assert!(
            webp.len() <= MAX_FRAME_STILL_BYTES,
            "still frame must fit the still cap: {} bytes",
            webp.len()
        );
        // A CEILING, not a target: 256 is under FRAME_DIM so it stays 256.
        assert_eq!(get_image_dimensions(&webp).unwrap(), (256, 256));
        assert_eq!(alpha_at(&webp, 128, 128, 256), 0, "the middle must stay transparent");
        assert_eq!(alpha_at(&webp, 2, 2, 256), 255, "the art must survive");
    }

    /// The ceiling rule for frames: a small source keeps its own size, so frames
    /// authored at 128x128 still encode to 128x128.
    #[test]
    fn a_small_frame_source_is_never_upscaled() {
        let png = make_frame_png(128, 128, 0.6);
        let (webp, animated) = process_avatar_frame(&png).expect("process frame");
        assert!(!animated);
        assert_eq!(
            get_image_dimensions(&webp).unwrap(),
            (128, 128),
            "128x128 in, 128x128 out - the ceiling never upscales"
        );

        // The same for an animated source, which takes the other branch.
        let apng = make_test_apng(128, 128, 0.6);
        let (webp, animated) = process_avatar_frame(&apng).expect("process animated frame");
        assert!(animated);
        assert_eq!(get_image_dimensions(&webp).unwrap(), (128, 128));
    }

    /// A frame source ABOVE the ceiling shrinks to it, square.
    #[test]
    fn a_large_frame_source_shrinks_to_the_ceiling() {
        let png = make_frame_png(900, 900, 0.6);
        let (webp, _) = process_avatar_frame(&png).expect("process frame");
        assert_eq!(get_image_dimensions(&webp).unwrap(), (FRAME_DIM, FRAME_DIM));
    }

    /// The wire cap and the authoring limit are the SAME number for frames
    /// too, for exactly the reason the Profile pin exists.
    #[test]
    fn frame_authoring_limit_equals_the_receipt_cap() {
        assert_eq!(
            MAX_FRAME_ANIMATED_BYTES,
            crate::node::assets::AssetKind::Frame.recv_cap(),
        );
        const {
            assert!(
                MAX_FRAME_STILL_BYTES <= MAX_FRAME_ANIMATED_BYTES,
                "a still frame can never be allowed to outgrow the animated cap"
            )
        };
    }

    #[test]
    fn avatar_frame_refuses_a_blocked_middle() {
        // No hole at all — the classic "I uploaded my avatar as a frame".
        let png = make_test_png(256, 256);
        let err = process_avatar_frame(&png).expect_err("a solid image is not a frame");
        assert!(
            err.contains("transparent"),
            "the refusal must say what is wrong: {err}"
        );
        // A hole smaller than the sampled disc is still a blocked middle.
        let png = make_frame_png(256, 256, 0.15);
        assert!(process_avatar_frame(&png).is_err(), "a 15% hole blocks the avatar");
    }

    #[test]
    fn avatar_frame_centre_crops_to_square() {
        // Wide source: the centred square survives, so the hole stays centred.
        // 200 is under the ceiling, so the square stays 200x200.
        let png = make_frame_png(400, 200, 0.7);
        let (webp, _) = process_avatar_frame(&png).expect("process frame");
        assert_eq!(get_image_dimensions(&webp).unwrap(), (200, 200));
        assert_eq!(alpha_at(&webp, 100, 100, 200), 0);
    }

    #[test]
    fn webp_preview_encodes_smaller_image() {
        let png = make_test_png(200, 100);
        let (webp_bytes, w, h) = convert_to_webp_preview(&png, 400).expect("encode");
        assert_eq!(w, 200);
        assert_eq!(h, 100);
        let decoded = load_bounded(&webp_bytes).expect("decode webp");
        assert_eq!(decoded.width(), 200);
        assert_eq!(decoded.height(), 100);
    }

    #[test]
    fn webp_preview_resizes_when_larger_than_max() {
        let png = make_test_png(1200, 600);
        let (webp_bytes, w, h) = convert_to_webp_preview(&png, 400).expect("encode");
        assert_eq!(w, 400);
        assert_eq!(h, 200); // preserved aspect ratio (1200:600 → 400:200)
        let decoded = load_bounded(&webp_bytes).expect("decode webp");
        assert_eq!(decoded.width(), 400);
        assert_eq!(decoded.height(), 200);
    }

    #[test]
    fn webp_preview_rejects_invalid_bytes() {
        let result = convert_to_webp_preview(b"not an image", 400);
        assert!(result.is_err());
    }

    #[test]
    fn webp_quality_setting_roundtrip() {
        assert_eq!(WebpQuality::from_setting("lossless"), WebpQuality::Lossless);
        assert_eq!(WebpQuality::from_setting("balanced"), WebpQuality::Balanced);
        assert_eq!(WebpQuality::from_setting("small"), WebpQuality::Small);
        // Unknown / missing → Balanced (default).
        assert_eq!(WebpQuality::from_setting(""), WebpQuality::Balanced);
        assert_eq!(WebpQuality::from_setting("garbage"), WebpQuality::Balanced);
        for q in [WebpQuality::Lossless, WebpQuality::Balanced, WebpQuality::Small] {
            assert_eq!(WebpQuality::from_setting(q.as_setting()), q);
        }
    }

    #[test]
    fn webp_quality_default_is_balanced() {
        assert_eq!(WebpQuality::default(), WebpQuality::Balanced);
    }

    #[test]
    fn convert_with_quality_lossless_preserves_dimensions() {
        let png = make_test_png(200, 100);
        let (webp_bytes, w, h) =
            convert_to_webp_with_quality(&png, WebpQuality::Lossless).expect("encode");
        assert_eq!(w, 200);
        assert_eq!(h, 100);
        let decoded = load_bounded(&webp_bytes).expect("decode webp");
        assert_eq!(decoded.width(), 200);
        assert_eq!(decoded.height(), 100);
    }

    #[test]
    fn convert_with_quality_balanced_preserves_dimensions() {
        let png = make_test_png(200, 100);
        let (webp_bytes, w, h) =
            convert_to_webp_with_quality(&png, WebpQuality::Balanced).expect("encode");
        assert_eq!(w, 200);
        assert_eq!(h, 100);
        let decoded = load_bounded(&webp_bytes).expect("decode webp");
        assert_eq!(decoded.width(), 200);
        assert_eq!(decoded.height(), 100);
    }

    #[test]
    fn convert_with_quality_small_preserves_dimensions() {
        let png = make_test_png(400, 300);
        let (webp_bytes, w, h) =
            convert_to_webp_with_quality(&png, WebpQuality::Small).expect("encode");
        assert_eq!(w, 400);
        assert_eq!(h, 300);
        let decoded = load_bounded(&webp_bytes).expect("decode webp");
        assert_eq!(decoded.width(), 400);
        assert_eq!(decoded.height(), 300);
    }

    #[test]
    fn small_tier_encodes_smaller_than_balanced() {
        // Solid colours compress trivially at any quality, so this needs varied
        // content for the quality difference to be visible.
        let mut buf = image::RgbaImage::new(256, 256);
        for (x, y, pixel) in buf.enumerate_pixels_mut() {
            let v = ((x ^ y) & 0xff) as u8;
            *pixel = image::Rgba([v, v.wrapping_mul(3), v.wrapping_add(128), 255]);
        }
        let mut png = Vec::new();
        let mut cursor = std::io::Cursor::new(&mut png);
        buf.write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode png");

        let (balanced, _, _) =
            convert_to_webp_with_quality(&png, WebpQuality::Balanced).expect("balanced");
        let (small, _, _) =
            convert_to_webp_with_quality(&png, WebpQuality::Small).expect("small");
        // Q=30 should produce a smaller (or equal) file than Q=50.
        assert!(
            small.len() <= balanced.len(),
            "Q=30 ({} bytes) should be <= Q=50 ({} bytes)",
            small.len(),
            balanced.len()
        );
    }

    /// Build a minimal 2-frame animated GIF in memory for test input.
    fn make_test_gif(w: u32, h: u32) -> Vec<u8> {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};

        let frame1 = RgbaImage::from_pixel(w, h, Rgba([255, 0, 0, 255]));
        let frame2 = RgbaImage::from_pixel(w, h, Rgba([0, 0, 255, 255]));

        let mut buf = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut buf);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            encoder
                .encode_frame(Frame::from_parts(
                    frame1,
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
            encoder
                .encode_frame(Frame::from_parts(
                    frame2,
                    0,
                    0,
                    Delay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
        }
        buf
    }

    #[test]
    fn gif_to_animated_webp_balanced() {
        let gif = make_test_gif(64, 48);
        let (webp_bytes, w, h) =
            convert_animation_to_webp(&gif, WebpQuality::Balanced).expect("encode");
        assert_eq!(w, 64);
        assert_eq!(h, 48);
        // WebP magic bytes: starts with "RIFF" ... "WEBP".
        assert!(webp_bytes.len() > 12);
        assert_eq!(&webp_bytes[0..4], b"RIFF");
        assert_eq!(&webp_bytes[8..12], b"WEBP");
    }

    #[test]
    fn gif_to_animated_webp_small() {
        let gif = make_test_gif(64, 48);
        let (webp_bytes, w, h) =
            convert_animation_to_webp(&gif, WebpQuality::Small).expect("encode");
        assert_eq!(w, 64);
        assert_eq!(h, 48);
        assert!(webp_bytes.len() > 12);
        assert_eq!(&webp_bytes[0..4], b"RIFF");
    }

    #[test]
    fn gif_to_animated_webp_lossless() {
        let gif = make_test_gif(64, 48);
        let (webp_bytes, w, h) =
            convert_animation_to_webp(&gif, WebpQuality::Lossless).expect("encode");
        assert_eq!(w, 64);
        assert_eq!(h, 48);
        assert!(webp_bytes.len() > 12);
        assert_eq!(&webp_bytes[0..4], b"RIFF");
        assert_eq!(&webp_bytes[8..12], b"WEBP");
    }

    #[test]
    fn gif_to_animated_webp_rejects_invalid() {
        let result = convert_animation_to_webp(b"not a gif", WebpQuality::Balanced);
        assert!(result.is_err());
    }

    /// Build a 2-frame animated WebP in memory (the GIF proxy's preferred
    /// full-variant format) for the decoder-path test.
    fn make_test_animated_webp(w: u32, h: u32) -> Vec<u8> {
        use image::{Rgba, RgbaImage};
        let mut encoder = webp_animation::Encoder::new((w, h)).unwrap();
        let f1 = RgbaImage::from_pixel(w, h, Rgba([255, 0, 0, 255]));
        let f2 = RgbaImage::from_pixel(w, h, Rgba([0, 0, 255, 255]));
        encoder.add_frame(f1.as_raw(), 0).unwrap();
        encoder.add_frame(f2.as_raw(), 120).unwrap();
        encoder.finalize(240).unwrap().to_vec()
    }

    /// Build a PNG and splice a chunk of `kind` in ahead of the first IDAT,
    /// which is where APNG's `acTL` is required to sit.
    fn png_with_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let png = make_test_png(8, 8);
        let idat = png
            .windows(4)
            .position(|w| w == b"IDAT")
            .expect("test PNG has an IDAT")
            - 4; // back up over the length field
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        chunk.extend_from_slice(kind);
        chunk.extend_from_slice(payload);
        chunk.extend_from_slice(&[0, 0, 0, 0]); // CRC — never checked here
        let mut out = png[..idat].to_vec();
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&png[idat..]);
        out
    }

    /// An avatar has to out-resolve the profile card (110 logical, 165 physical
    /// at 1.5x); a server icon does not, and its still replicates in the CRDT.
    #[test]
    fn avatar_out_resolves_the_profile_card_and_server_icons_stay_small() {
        assert!(
            AVATAR_DIM >= 165,
            "AVATAR_DIM {AVATAR_DIM} would be upscaled by the 110pt profile card at 1.5x"
        );
        assert!(SERVER_ICON_DIM < AVATAR_DIM);

        let png = make_test_png(400, 260);
        let avatar = process_avatar_image(&png).expect("avatar");
        assert_eq!(get_image_dimensions(&avatar).unwrap(), (AVATAR_DIM, AVATAR_DIM));

        let icon = process_still_avatar(&png, SERVER_ICON_DIM).expect("server icon");
        assert_eq!(
            get_image_dimensions(&icon).unwrap(),
            (SERVER_ICON_DIM, SERVER_ICON_DIM)
        );
    }

    /// A source already at the target edge must not be resampled: ringing on
    /// flat art measurably COSTS bytes (64% larger at 224 downscaled to 184).
    #[test]
    fn a_source_already_at_the_target_edge_is_not_resampled() {
        let exact = make_test_png(AVATAR_DIM, AVATAR_DIM);
        let out = process_avatar_image(&exact).expect("avatar");
        assert_eq!(get_image_dimensions(&out).unwrap(), (AVATAR_DIM, AVATAR_DIM));
    }

    // ── A REAL APNG, built by hand ──────────────────────────────────────
    //
    // A real one (fcTL + fdAT), because a fixture carrying only `acTL` proves
    // detection and lets every processor that flattens an APNG pass anyway.
    // Self-contained: deflate "stored" blocks need no zlib or crc32 dependency.

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    /// zlib stream made of uncompressed ("stored") deflate blocks.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let mut it = data.chunks(65_535).peekable();
        if it.peek().is_none() {
            out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
        }
        while let Some(c) = it.next() {
            out.push(if it.peek().is_none() { 1 } else { 0 });
            out.extend_from_slice(&(c.len() as u16).to_le_bytes());
            out.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
            out.extend_from_slice(c);
        }
        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_in = kind.to_vec();
        crc_in.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
        out
    }

    /// Raw RGBA scanlines (filter 0) with a transparent centre square of `hole`
    /// (a fraction of the canvas), so frame art clears the see-through gate.
    fn apng_rows(w: u32, h: u32, hole: f32, rgb: [u8; 3]) -> Vec<u8> {
        let (hw, hh) = ((w as f32 * hole) as u32, (h as f32 * hole) as u32);
        let (x0, y0) = ((w - hw) / 2, (h - hh) / 2);
        let mut rows = Vec::with_capacity((h * (1 + w * 4)) as usize);
        for y in 0..h {
            rows.push(0); // filter: none
            for x in 0..w {
                let inside =
                    hole > 0.0 && x >= x0 && x < x0 + hw && y >= y0 && y < y0 + hh;
                if inside {
                    rows.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    rows.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
        rows
    }

    /// A genuine 2-frame APNG: `acTL`, an `fcTL` BEFORE `IDAT` (so the default
    /// image is frame 0, as Steam writes them), then `fcTL` + `fdAT` for frame 1.
    fn make_test_apng(w: u32, h: u32, hole: f32) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();

        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace
        out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));

        let mut actl = 2u32.to_be_bytes().to_vec(); // 2 frames
        actl.extend_from_slice(&0u32.to_be_bytes()); // loop forever
        out.extend_from_slice(&png_chunk(b"acTL", &actl));

        let fctl = |seq: u32| {
            let mut f = seq.to_be_bytes().to_vec();
            f.extend_from_slice(&w.to_be_bytes());
            f.extend_from_slice(&h.to_be_bytes());
            f.extend_from_slice(&0u32.to_be_bytes()); // x_offset
            f.extend_from_slice(&0u32.to_be_bytes()); // y_offset
            f.extend_from_slice(&100u16.to_be_bytes()); // delay numerator
            f.extend_from_slice(&1000u16.to_be_bytes()); // denominator -> 100ms
            f.extend_from_slice(&[0, 0]); // dispose NONE, blend SOURCE
            f
        };

        out.extend_from_slice(&png_chunk(b"fcTL", &fctl(0)));
        out.extend_from_slice(&png_chunk(
            b"IDAT",
            &zlib_stored(&apng_rows(w, h, hole, [220, 40, 40])),
        ));
        out.extend_from_slice(&png_chunk(b"fcTL", &fctl(1)));
        let mut fdat = 2u32.to_be_bytes().to_vec();
        fdat.extend_from_slice(&zlib_stored(&apng_rows(w, h, hole, [40, 40, 220])));
        out.extend_from_slice(&png_chunk(b"fdAT", &fdat));
        out.extend_from_slice(&png_chunk(b"IEND", b""));
        out
    }

    /// An APNG of `frames` frames of coloured noise in 2 px blocks around a
    /// transparent middle: the busiest art a frame can be, as no two frames share
    /// a pixel and lossy WebP has nothing to reuse.
    fn make_busy_apng(side: u32, frames: u32, hole: f32) -> Vec<u8> {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (hw, x0) = ((side as f32 * hole) as u32, (side - (side as f32 * hole) as u32) / 2);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = side.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&side.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        out.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        let mut actl = frames.to_be_bytes().to_vec();
        actl.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&png_chunk(b"acTL", &actl));
        let mut seq = 0u32;
        for f in 0..frames {
            let mut block = vec![[0u8; 3]; ((side / 2 + 1) * (side / 2 + 1)) as usize];
            for b in block.iter_mut() {
                let r = next();
                *b = [r as u8, (r >> 8) as u8, (r >> 16) as u8];
            }
            let mut rows = Vec::with_capacity((side * (1 + side * 4)) as usize);
            for y in 0..side {
                rows.push(0);
                for x in 0..side {
                    let inside = x >= x0 && x < x0 + hw && y >= x0 && y < x0 + hw;
                    if inside {
                        rows.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let c = block[((y / 2) * (side / 2 + 1) + x / 2) as usize];
                        rows.extend_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                }
            }
            let mut fctl = seq.to_be_bytes().to_vec();
            seq += 1;
            fctl.extend_from_slice(&side.to_be_bytes());
            fctl.extend_from_slice(&side.to_be_bytes());
            fctl.extend_from_slice(&[0; 8]);
            fctl.extend_from_slice(&50u16.to_be_bytes());
            fctl.extend_from_slice(&1000u16.to_be_bytes());
            fctl.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&png_chunk(b"fcTL", &fctl));
            if f == 0 {
                out.extend_from_slice(&png_chunk(b"IDAT", &zlib_stored(&rows)));
            } else {
                let mut fdat = seq.to_be_bytes().to_vec();
                seq += 1;
                fdat.extend_from_slice(&zlib_stored(&rows));
                out.extend_from_slice(&png_chunk(b"fdAT", &fdat));
            }
        }
        out.extend_from_slice(&png_chunk(b"IEND", b""));
        out
    }

    /// #196: rungs shrink from the SOURCE's own side, capped at the ceiling,
    /// and stop at the floor; nothing is ever upscaled.
    #[test]
    fn frame_rungs_shrink_from_the_source_down_to_the_floor() {
        assert_eq!(frame_rung_side(224, 1000), 224);
        assert_eq!(frame_rung_side(224, 750), 168);
        assert_eq!(frame_rung_side(224, 500), FRAME_MIN_SIDE, "never under the floor");
        assert_eq!(frame_rung_side(900, 1000), FRAME_DIM);
        assert_eq!(frame_rung_side(900, 500), FRAME_DIM / 2);
        assert_eq!(frame_rung_side(100, 500), 100, "a source under the floor keeps its own side");
        for &(per_mille, _) in &FRAME_LADDER {
            for side in [1, 64, 127, 128, 129, 224, 511, 512, 513, 4096, u32::MAX] {
                let s = frame_rung_side(side, per_mille);
                assert!(s <= side && s <= FRAME_DIM && s >= FRAME_MIN_SIDE.min(side), "{side} @{per_mille}: {s}");
            }
        }
    }

    /// #196: a busy 224 px APNG. The old rungs were ceilings on 512, so this
    /// source never shrank, only its quality dropped, and it was refused.
    #[test]
    fn a_busy_small_animation_shrinks_until_it_fits_the_frame_cap() {
        let apng = make_busy_apng(224, 64, 0.6);
        let (webp, animated) =
            process_avatar_frame(&apng).expect("a busy 224 px frame fits once it shrinks");
        assert!(animated);
        assert!(webp.len() <= MAX_FRAME_ANIMATED_BYTES, "{} bytes", webp.len());
        let (w, h) = get_image_dimensions(&webp).unwrap();
        assert!(w == h && (FRAME_MIN_SIDE..224).contains(&w), "{w}x{h}");
        let kept = webp_animation::Decoder::new(&webp).unwrap().into_iter().count();
        assert_eq!(kept, 64, "shrinking keeps every frame");
    }

    /// A frame just over the cap at its own size drops quality first and keeps
    /// its side: shrinking is for the busy ones.
    #[test]
    fn a_frame_just_over_the_cap_keeps_its_size() {
        let apng = make_busy_apng(224, 50, 0.6);
        let (webp, _) = process_avatar_frame(&apng).expect("fits at a lower quality");
        assert!(webp.len() <= MAX_FRAME_ANIMATED_BYTES);
        assert_eq!(get_image_dimensions(&webp).unwrap(), (224, 224));
    }

    /// Fine noise that lossy WebP keeps at quality 80 and smooths away at 65: a
    /// side whose first encode is far over the cap can still fit at a later
    /// quality of the same side, so no rung is skipped on its size.
    #[test]
    fn a_frame_that_fits_only_at_a_later_quality_rung_is_accepted() {
        let side = 256u32;
        let hole = (side as f32 * 0.6) as u32;
        let x0 = (side - hole) / 2;
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let frames: Vec<(image::RgbaImage, i32)> = (0..190)
            .map(|_| {
                let img = image::RgbaImage::from_fn(side, side, |x, y| {
                    if (x0..x0 + hole).contains(&x) && (x0..x0 + hole).contains(&y) {
                        return image::Rgba([0, 0, 0, 0]);
                    }
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let n = |k: u32| ((seed >> k) as i32 & 0xFF) * 32 / 255 - 16;
                    let c = |base: u32, k: u32| (base as i32 + n(k)).clamp(0, 255) as u8;
                    image::Rgba([c(x / 2, 0), c(y / 2, 8), c(128, 16), 255])
                });
                (img, 100)
            })
            .collect();
        let first = encode_animation_frames(&frames, (side, side), FRAME_LADDER[0].1).unwrap();
        assert!(first.len() > MAX_FRAME_ANIMATED_BYTES / 2 * 3, "the fixture starts far over the cap: {}", first.len());
        let (webp, animated) = encode_frame_animation(&frames).expect("fits at the next quality");
        assert!(animated && webp.len() <= MAX_FRAME_ANIMATED_BYTES);
        assert_eq!(get_image_dimensions(&webp).unwrap(), (side, side), "at its own side");
    }

    /// #196: a frame no rung can fit is refused with what limits it and what to
    /// change, in words Dart shows as they are (no generic size phrase, which
    /// `friendlyError` swaps for "Try something smaller").
    #[test]
    fn a_frame_that_cannot_fit_says_what_to_change() {
        // 128 px is the floor, so only quality can drop, and 200 noise frames never fit.
        let apng = make_busy_apng(FRAME_MIN_SIDE, 200, 0.6);
        let err = process_avatar_frame(&apng).expect_err("200 frames of noise never fit 1 MB");
        assert_eq!(err, frame_anim_over_cap_error());
        assert!(err.contains("1 MB") && err.contains("shorter") && err.contains("colours"), "{err}");
        let still = frame_still_over_cap_error();
        assert!(still.contains("256 KB") && still.contains("colours"), "{still}");
        for message in [err, still] {
            let lower = message.to_lowercase();
            for generic in ["too large", "too big", "too long", "exceeds"] {
                assert!(!lower.contains(generic), "{message}");
            }
            assert!(message.len() <= 160 && !message.contains('\u{2014}'), "{message}");
        }
    }

    fn save(data: &[u8], target: &str) -> Result<Vec<u8>, String> {
        convert_for_save(data, save_format(target)?, std::time::Instant::now() + SAVE_MAX_TIME)
    }

    fn far() -> std::time::Instant {
        std::time::Instant::now() + SAVE_MAX_TIME
    }

    fn sent_animation() -> Vec<u8> {
        let (webp, _, _) =
            convert_animation_to_webp(&make_test_apng(64, 64, 0.0), WebpQuality::Balanced).unwrap();
        assert!(is_animated_webp(&webp));
        webp
    }

    /// #195: a sent APNG is stored as an animated WebP, and Save offers PNG
    /// first; the PNG it wrote held frame 0 alone.
    #[test]
    fn saving_a_sent_animation_as_png_keeps_it_moving() {
        let webp = sent_animation();
        let png = save(&webp, "png").expect("save as png");
        assert!(is_apng(&png), "Save as PNG writes an APNG, not a still");
        assert!(super::super::image_check::check(&png).is_ok(), "and one every viewer can open");
        let frames = decode_animation_frames(&png).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!((frames[0].1, frames[1].1), (100, 100), "frame timing survives");
        let (red, blue) = (frames[0].0.get_pixel(32, 32).0, frames[1].0.get_pixel(32, 32).0);
        assert!(red[0] > 150 && red[2] < 100, "frame 0 is red: {red:?}");
        assert!(blue[2] > 150 && blue[0] < 100, "frame 1 is blue: {blue:?}");

        let gif = save(&webp, "GIF").expect("save as gif");
        assert!(gif.starts_with(b"GIF8"));
        assert_eq!(decode_animation_frames(&gif).unwrap().len(), 2, "Save as GIF keeps both frames");

        // Frames that disagree with the count heading the APNG are an error.
        let cap = super::super::image_check::Budget::PEER.max_bytes;
        assert!(encode_saved_apng(&webp, 2, cap, far()).is_ok());
        assert!(encode_saved_apng(&webp, 3, cap, far()).is_err(), "fewer frames than counted");
        assert!(encode_saved_apng(&webp, 1, cap, far()).is_err(), "more frames than counted");

        // A copy that would outgrow the cap stops there and says what to do.
        for err in [encode_saved_apng(&webp, 2, 64, far()), encode_saved_gif(&webp, 64, far())] {
            assert_eq!(err, Err(save_cap_error()));
        }

        // JPEG holds one picture: the first frame, as before.
        let jpg = save(&webp, "jpg").expect("save as jpg");
        assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF]));
        assert_eq!(save(&webp, "tiff"), Err(SAVE_UNSUPPORTED.to_string()));
    }

    #[test]
    fn saving_a_still_webp_as_png_stays_a_plain_png() {
        let (webp, _, _) =
            convert_to_webp_with_quality(&make_test_png(40, 30), WebpQuality::Balanced).unwrap();
        let png = save(&webp, "png").unwrap();
        assert!(png.starts_with(b"\x89PNG") && !is_apng(&png));
        assert_eq!(get_image_dimensions(&png).unwrap(), (40, 30));
    }

    /// A long animation as APNG or GIF stops between frames once its time is up,
    /// and says to save it as WebP, never "too long" (which Dart turns into "Try
    /// something smaller") nor a timeout (which reads "Try again in a moment").
    #[test]
    fn a_save_past_its_deadline_stops_between_frames_and_suggests_webp() {
        let webp = sent_animation();
        let gone = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1)).unwrap();
        for format in [ImageFormat::Png, ImageFormat::Gif] {
            assert_eq!(convert_for_save(&webp, format, gone), Err(save_deadline_error(format)));
        }
        // An APNG source counts its frames with a decode: that pass stops too.
        let apng = make_test_apng(64, 64, 0.0);
        assert_eq!(count_frames(&apng, gone), Err(save_deadline_error(ImageFormat::Png)));
        assert_eq!(convert_for_save(&apng, ImageFormat::Png, gone), Err(save_deadline_error(ImageFormat::Png)));
        // A still decodes in one call, which cannot stop midway: past the deadline
        // after it, nothing is encoded.
        let (still, _, _) = convert_to_webp_with_quality(&make_test_png(40, 30), WebpQuality::Balanced).unwrap();
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Bmp, ImageFormat::Gif] {
            assert_eq!(convert_for_save(&still, format, gone), Err(save_still_deadline_error(format)));
        }
        assert!(save_still_deadline_error(ImageFormat::Jpeg).contains("picture into a JPEG"));
        assert!(save_deadline_error(ImageFormat::Gif).contains("GIF"));
        assert!(save_deadline_error(ImageFormat::Png).contains(&format!("{} seconds", SAVE_MAX_TIME.as_secs())));
    }

    /// The count heading the APNG comes from the WebP's own chunks, walked only
    /// as far as the file holds: a crafted chunk size never loops or panics.
    #[test]
    fn a_webp_frame_count_walks_only_what_the_file_holds() {
        assert_eq!(count_frames(&sent_animation(), far()), Ok(2));
        let mut crafted = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0".to_vec();
        crafted.extend_from_slice(b"ANMF\xf0\xff\xff\xff");
        assert!(is_animated_webp(&crafted));
        assert_eq!(count_frames(&crafted, far()), Ok(1));
        crafted.extend_from_slice(b"ANMF\xff\xff\xff\xff");
        assert_eq!(count_frames(&crafted, far()), Ok(1), "a size past the end ends the walk");
        assert_eq!(count_frames(&crafted[..30], far()), Ok(0), "a cut header ends it too");
    }

    #[test]
    fn a_real_apng_decodes_into_its_frames() {
        let apng = make_test_apng(64, 64, 0.0);
        assert!(is_apng(&apng));
        assert!(is_animated_image(&apng));
        assert!(!is_animated_webp(&apng), "an APNG is not an animated WebP");

        let frames = decode_animation_frames(&apng).expect("decode apng");
        assert_eq!(frames.len(), 2, "both the IDAT frame and the fdAT frame");
        assert_eq!((frames[0].0.width(), frames[0].0.height()), (64, 64));
        assert_eq!(frames[0].1, 100, "100/1000s reads as 100ms");
    }

    /// A `GIF8` branch lets an APNG fall through to the still path, where it
    /// uploads "successfully" and then never moves. Every processor is pinned.
    #[test]
    fn an_apng_stays_animated_through_every_processor() {
        // Frame art needs a see-through middle to clear the authoring gate.
        let frame_src = make_test_apng(128, 128, 0.6);
        let (art, animated) = process_avatar_frame(&frame_src).expect("frame");
        assert!(animated, "an APNG avatar frame must stay ANIMATED");
        assert!(is_animated_webp(&art));

        let src = make_test_apng(128, 128, 0.0);

        let (emote, animated) = process_emote_image(&src).expect("emote");
        assert!(animated, "an APNG emote must stay animated");
        assert!(is_animated_webp(&emote));

        let (banner, animated) = process_server_banner_image(&src).expect("server banner");
        assert!(animated, "an APNG server banner must stay animated");
        assert!(is_animated_webp(&banner));

        let (sticker, _, _, animated) = process_sticker_for_send(&src).expect("sticker");
        assert!(animated, "an APNG sticker must stay animated");
        assert!(is_animated_webp(&sticker));

        let (gif, _, _, animated) = process_gif_for_send(&src).expect("gif send");
        assert!(animated, "an APNG picked as a GIF must stay animated");
        assert!(is_animated_webp(&gif));

        let art = process_showcase_artwork(&src).expect("showcase artwork");
        assert!(is_animated_webp(&art), "APNG showcase artwork must stay animated");

        let (file, _, _) =
            convert_animation_to_webp(&src, WebpQuality::Balanced).expect("file send");
        assert!(is_animated_webp(&file), "an APNG sent as a file must stay animated");

        let (anim, still) = process_user_avatar_anim(&src).expect("avatar");
        assert!(is_animated_webp(&anim));
        assert!(!is_animated_image(&still), "the companion is a still");

        let (anim, _) = process_user_banner_anim(&src).expect("banner");
        assert!(is_animated_webp(&anim));
    }

    #[test]
    fn apng_reads_as_animated_and_a_still_png_does_not() {
        // num_frames = 2, num_plays = 0
        let apng = png_with_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
        assert!(is_apng(&apng), "acTL before IDAT must read as APNG");
        assert!(is_animated_image(&apng));
        // ...but it is NOT an animated WebP, which is what gates passthrough.
        assert!(!is_animated_webp(&apng));

        let still = make_test_png(8, 8);
        assert!(!is_apng(&still));
        assert!(!is_animated_image(&still));
    }

    /// `acTL` occurring by chance inside compressed pixel data must not count;
    /// walking chunks by length rather than searching for bytes is what does it.
    #[test]
    fn actl_bytes_inside_a_chunk_payload_are_not_an_apng() {
        let decoy = png_with_chunk(b"tEXt", b"note\0acTL and more text");
        assert!(
            !is_apng(&decoy),
            "acTL inside a tEXt payload must not read as APNG"
        );
        assert!(!is_animated_image(&decoy));
    }

    #[test]
    fn animated_webp_and_gif_still_read_as_animated() {
        let webp = make_test_animated_webp(16, 16);
        assert!(is_animated_webp(&webp));
        assert!(is_animated_image(&webp));

        let gif = make_test_gif(16, 16);
        assert!(is_animated_image(&gif));
        assert!(!is_animated_webp(&gif), "a GIF is not an animated WebP");

        assert!(!is_animated_image(b"not an image at all"));
        assert!(!is_animated_image(&[]));
    }

    /// An APNG must not upload as a frozen first frame.
    #[test]
    fn server_avatar_anim_accepts_an_apng() {
        let icon = process_server_avatar_anim(&make_test_apng(128, 128, 0.0))
            .expect("an APNG server icon must convert");
        assert!(is_animated_webp(&icon), "and must stay animated");
    }

    // ── Stream overlay images ───────────────────────────────────────────

    #[test]
    fn an_overlay_image_keeps_its_aspect_and_is_never_enlarged() {
        let (tall, w, h, animated) = process_overlay_image(&make_test_png(300, 900)).expect("tall still");
        assert!(!animated);
        assert_eq!((w, h), (170, OVERLAY_DIM), "the longest side comes down to the ceiling");
        assert_eq!(get_image_dimensions(&tall).unwrap(), (w, h));
        assert!(tall.len() <= MAX_OVERLAY_IMAGE_BYTES);

        let (_, w, h, _) = process_overlay_image(&make_test_png(120, 80)).expect("small still");
        assert_eq!((w, h), (120, 80), "a small source is never upscaled");
    }

    #[test]
    fn an_overlay_animation_stays_animated_from_gif_and_apng() {
        for (what, src) in [("gif", make_test_gif(700, 350)), ("apng", make_test_apng(200, 400, 0.0))] {
            let (webp, w, h, animated) = process_overlay_image(&src).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(animated, "{what} must stay animated");
            assert!(is_animated_webp(&webp), "{what}");
            assert!(w.max(h) <= OVERLAY_DIM, "{what}: {w}x{h}");
            assert_eq!(get_image_dimensions(&webp).unwrap(), (w, h));
        }
        let (_, w, h, _) = process_overlay_image(&make_test_gif(700, 350)).unwrap();
        assert_eq!((w, h), (OVERLAY_DIM, 256));
    }

    #[test]
    fn an_overlay_animation_over_the_decoded_budget_is_refused_with_advice() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let mut buf = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut buf);
            for i in 0..140u32 {
                let img = RgbaImage::from_pixel(512, 512, Rgba([(i % 256) as u8, 0, 0, 255]));
                encoder.encode_frame(Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        let err = process_overlay_image(&buf).expect_err("140 frames at 512x512 is over the budget");
        assert!(err.contains("fits at 512x512"), "{err}");
    }

    /// An animated container naming `frames` ANMF chunks on a `side` square canvas.
    fn anmf_container(side: u32, frames: usize) -> Vec<u8> {
        let s1 = side - 1;
        let mut body = b"WEBPVP8X".to_vec();
        body.extend_from_slice(&10u32.to_le_bytes());
        body.extend_from_slice(&[0x02, 0, 0, 0, s1 as u8, (s1 >> 8) as u8, 0, s1 as u8, (s1 >> 8) as u8, 0]);
        for _ in 0..frames {
            body.extend_from_slice(b"ANMF");
            body.extend_from_slice(&17u32.to_le_bytes());
            body.extend_from_slice(&[7u8; 18]); // 17 bytes and the pad byte
        }
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// An image from an answer is held to the authoring budget before it is stored:
    /// the frames a decoder would hold at the canvas size, read from the container.
    #[test]
    fn a_received_overlay_animation_is_held_to_the_authoring_budget() {
        let (ours, ..) = process_overlay_image(&make_test_gif(300, 200)).unwrap();
        assert!(received_overlay_image_fits(&ours), "CONTROL: what we author fits");
        let at_budget = MAX_OVERLAY_DECODED_BYTES / (512 * 512 * 4);
        assert!(received_overlay_image_fits(&anmf_container(512, at_budget)), "CONTROL: at the budget");
        assert!(!received_overlay_image_fits(&anmf_container(512, at_budget + 1)), "one frame over the budget");
        assert!(received_overlay_image_fits(&anmf_container(64, at_budget + 1)), "a smaller canvas holds more frames");
        assert!(!received_overlay_image_fits(&anmf_container(513, 1)), "a canvas over the ceiling");
        assert!(!received_overlay_image_fits(&anmf_container(64, 0)), "an animation without frames");
        let mut cut = anmf_container(64, 3);
        cut.truncate(cut.len() - 5);
        assert!(!received_overlay_image_fits(&cut), "a container shorter than its RIFF size");
        let mut overrun = anmf_container(64, 3);
        let at = overrun.len() - 22;
        overrun[at..at + 4].copy_from_slice(&9999u32.to_le_bytes());
        assert!(!received_overlay_image_fits(&overrun), "a chunk running past the body");
        let mut big = anmf_container(64, 1);
        big.resize(MAX_OVERLAY_IMAGE_BYTES + 1, 0);
        assert!(!received_overlay_image_fits(&big), "over the size cap");
        assert!(!received_overlay_image_fits(b"GIF89a not a webp at all"), "not a WebP");
    }

    #[test]
    fn a_background_is_cropped_to_16_by_10_and_only_ever_shrunk() {
        for ((w, h), want) in [((3200, 1000), (1600, 1000)), ((1000, 3200), (1000, 625)), ((320, 200), (320, 200))] {
            let (still, animation) = process_profile_background(&make_test_png(w, h)).expect("still");
            assert_eq!(get_image_dimensions(&still).unwrap(), want, "{w}x{h}");
            assert!(animation.is_none() && received_background_fits(&still, false));
        }
        let (still, animation) = process_profile_background(&make_test_gif(1920, 1200)).expect("animation");
        let animation = animation.expect("a source that moves keeps moving");
        assert!(is_animated_webp(&animation) && !is_animated_image(&still));
        assert_eq!(get_image_dimensions(&animation).unwrap(), (960, 600));
        assert_eq!(get_image_dimensions(&still).unwrap(), (960, 600));
        assert!(received_background_fits(&animation, true) && received_background_fits(&still, false));
        assert!(process_profile_background(b"not an image at all").is_err());
        assert!(process_profile_background(&vec![0u8; MAX_PROFILE_SOURCE_BYTES + 1]).is_err());
    }

    /// A hostile owner's blob is held to what we author, per part: a still that moves
    /// would play for a person who asked for reduced motion.
    #[test]
    fn a_received_background_is_held_to_the_authoring_budget() {
        let (still, animation) = process_profile_background(&make_test_gif(320, 200)).unwrap();
        let animation = animation.unwrap();
        assert!(!received_background_fits(&animation, false), "a still that moves");
        assert!(!received_background_fits(&still, true), "an animation that does not");
        // `anmf_container` draws a square canvas: 960 on a side holds 36 frames.
        let at_budget = MAX_PROFILE_DECODED_BYTES / (960 * 960 * 4);
        assert!(received_background_fits(&anmf_container(960, at_budget), true), "CONTROL: at the budget");
        assert!(!received_background_fits(&anmf_container(960, at_budget + 1), true), "one frame over");
        assert!(!received_background_fits(&anmf_container(961, 1), true), "an animation's canvas over the ceiling");
        let big = encode_lossy_webp_still(&vec![9u8; 1601 * 10 * 4], 1601, 10, 80.0).unwrap();
        assert!(!received_background_fits(&big, false), "a still over the ceiling");
        let mut fat = anmf_container(64, 1);
        fat.resize(MAX_PROFILE_ANIM_BYTES + 1, 0);
        assert!(!received_background_fits(&fat, true), "over the size cap");
        let mut fat = still.clone();
        fat.resize(MAX_BACKGROUND_STILL_BYTES + 1, 0);
        assert!(!received_background_fits(&fat, false), "a still over the size cap");
    }

    #[test]
    fn an_overlay_source_that_is_not_an_image_is_refused() {
        assert!(process_overlay_image(b"not an image at all").is_err());
        assert!(process_overlay_image(&vec![0u8; MAX_PROFILE_SOURCE_BYTES + 1]).is_err());
    }

    // ── Animated profile media (avatar + banner on the asset rail) ──────

    /// The wire cap and the authoring limit are the SAME number by construction;
    /// a drift silently produces blobs the other side refuses.
    #[test]
    fn profile_anim_authoring_limit_equals_the_receipt_cap() {
        assert_eq!(
            MAX_PROFILE_ANIM_BYTES,
            crate::node::assets::AssetKind::Profile.recv_cap(),
        );
    }

    #[test]
    fn animated_avatar_lands_at_avatar_dim_with_a_still_companion() {
        // Above the ceiling in both axes, so the square crop has to shrink.
        let gif = make_test_gif(800, 640);
        let (anim, still) = process_user_avatar_anim(&gif).expect("process avatar");

        assert!(is_animated_webp(&anim), "the animated half must stay animated");
        assert_eq!(
            get_image_dimensions(&anim).unwrap(),
            (AVATAR_DIM, AVATAR_DIM),
            "a source above the ceiling is square-cropped down to it"
        );
        assert!(anim.len() <= MAX_PROFILE_ANIM_BYTES);

        assert!(!is_animated_image(&still), "the companion is a STILL");
        assert_eq!(get_image_dimensions(&still).unwrap(), (AVATAR_DIM, AVATAR_DIM));
    }

    /// The point of the ceiling: a small source keeps its own size. Upscaling
    /// invents no detail and multiplies the RGBA every viewer holds.
    #[test]
    fn a_small_animated_source_is_never_upscaled() {
        let gif = make_test_gif(96, 96);
        let (anim, still) = process_user_avatar_anim(&gif).expect("process avatar");
        assert_eq!(get_image_dimensions(&anim).unwrap(), (96, 96));
        assert_eq!(get_image_dimensions(&still).unwrap(), (96, 96));

        // 300x120 is exactly 2.5:1, so nothing is cropped and nothing scaled up.
        let gif = make_test_gif(300, 120);
        let (anim, still) = process_user_banner_anim(&gif).expect("process banner");
        assert_eq!(get_image_dimensions(&anim).unwrap(), (300, 120));
        assert_eq!(get_image_dimensions(&still).unwrap(), (300, 120));

        // ...and the STILL path carries the same rule.
        let png = make_test_png(300, 120);
        let still = process_banner_image(&png).expect("still banner");
        assert_eq!(get_image_dimensions(&still).unwrap(), (300, 120));

        // A taller source is cropped to 2.5:1 and still never upscaled.
        let png = make_test_png(300, 200);
        let still = process_banner_image(&png).expect("still banner");
        assert_eq!(get_image_dimensions(&still).unwrap(), (300, 120));
    }

    #[test]
    fn animated_banner_crops_to_2_5to1_under_the_1200x480_ceiling() {
        // 1200x900 is taller than 2.5:1, so the crop lands on the ceiling exactly.
        let gif = make_test_gif(1200, 900);
        let (anim, still) = process_user_banner_anim(&gif).expect("process banner");
        assert_eq!(get_image_dimensions(&anim).unwrap(), (BANNER_W, BANNER_H));
        assert_eq!(get_image_dimensions(&still).unwrap(), (BANNER_W, BANNER_H));
        assert!(anim.len() <= MAX_PROFILE_ANIM_BYTES);
        assert_eq!(
            BANNER_W * 2,
            BANNER_H * 5,
            "the stored banner box has to stay 2.5:1"
        );
    }

    /// A screen recording used as a banner is refused with advice, never
    /// silently decimated: nobody's art is degraded behind their back.
    #[test]
    fn an_over_long_animation_is_refused_with_the_length_that_fits() {
        let per_frame = BANNER_W as usize * BANNER_H as usize * 4;
        let budget = MAX_PROFILE_DECODED_BYTES / per_frame;

        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let mut buf = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut buf);
            for i in 0..(budget + 4) {
                let shade = (i % 256) as u8;
                encoder
                    .encode_frame(Frame::from_parts(
                        RgbaImage::from_pixel(BANNER_W, BANNER_H, Rgba([shade, 20, 40, 255])),
                        0,
                        0,
                        Delay::from_numer_denom_ms(100, 1),
                    ))
                    .unwrap();
            }
        }
        let err = process_user_banner_anim(&buf).expect_err("must refuse");
        assert!(err.contains("too long"), "unexpected error: {err}");
        assert!(err.contains('s'), "the message must name a length: {err}");
    }

    #[test]
    fn gif_for_send_reencodes_and_downsizes_gif() {
        let gif = make_test_gif(600, 300);
        let (webp, w, h, animated) = process_gif_for_send(&gif).expect("process");
        assert_eq!(&webp[0..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
        assert_eq!((w, h), (480, 240));
        assert!(animated);
        assert!(webp.len() <= 2_097_152);
    }

    #[test]
    fn gif_for_send_reencodes_animated_webp_no_passthrough() {
        let src = make_test_animated_webp(600, 600);
        let (webp, w, h, animated) = process_gif_for_send(&src).expect("process");
        // Re-encoded, never passed through: dims must have shrunk to the cap.
        assert_eq!((w, h), (480, 480));
        assert!(animated);
        assert_eq!(&webp[0..4], b"RIFF");
    }

    #[test]
    fn gif_for_send_small_input_keeps_dims() {
        let src = make_test_animated_webp(200, 100);
        let (_, w, h, animated) = process_gif_for_send(&src).expect("process");
        assert_eq!((w, h), (200, 100));
        assert!(animated);
    }

    #[test]
    fn gif_for_send_still_input_is_single_frame() {
        let png = make_test_png(700, 350);
        let (webp, w, h, animated) = process_gif_for_send(&png).expect("process");
        assert_eq!((w, h), (480, 240));
        assert!(!animated);
        assert_eq!(&webp[0..4], b"RIFF");
    }

    #[test]
    fn gif_for_send_rejects_garbage() {
        assert!(process_gif_for_send(b"definitely not an image").is_err());
    }

    // ── Stickers ──────────────────────────────────────────────────────

    #[test]
    fn sticker_for_send_fits_its_own_box_and_cap() {
        let png = make_test_png(1400, 700);
        let (webp, w, h, animated) = process_sticker_for_send(&png).expect("process");
        // 512, not the GIF pipeline's 480 — same helper, different bounds.
        assert_eq!((w, h), (512, 256));
        assert!(!animated);
        assert_eq!(&webp[0..4], b"RIFF");
        assert!(
            webp.len() <= crate::node::assets::AssetKind::Sticker.recv_cap(),
            "authoring must land under the kind's receipt cap, else it could \
             never be pulled back: {} bytes",
            webp.len()
        );
    }

    #[test]
    fn sticker_for_send_never_upscales() {
        let png = make_test_png(200, 120);
        let (_, w, h, _) = process_sticker_for_send(&png).expect("process");
        assert_eq!((w, h), (200, 120));
    }

    /// A cut-out must still be a cut-out afterwards. Decoded through
    /// `webp_animation`: the image crate reports alpha 255 for an ANMF container.
    #[test]
    fn sticker_keeps_its_cut_out() {
        let png = make_cutout_png(256, 256);
        let (webp, w, h, _) = process_sticker_for_send(&png).expect("process");
        assert_eq!((w, h), (256, 256));
        assert_eq!(alpha_at(&webp, 4, 4, w), 0, "transparent half must stay transparent");
        assert_eq!(alpha_at(&webp, w - 4, 4, w), 255, "opaque half must stay opaque");
    }

    #[test]
    fn animated_sticker_stays_animated_and_bounded() {
        let src = make_test_animated_webp(900, 900);
        let (webp, w, h, animated) = process_sticker_for_send(&src).expect("process");
        assert_eq!((w, h), (512, 512));
        assert!(animated);
        assert!(webp.len() <= crate::node::assets::AssetKind::Sticker.recv_cap());
    }

    #[test]
    fn sticker_for_send_rejects_garbage() {
        let err = process_sticker_for_send(b"not an image").expect_err("must fail");
        // The label must name what the USER picked, not the shared helper.
        assert!(!err.contains("GIF"), "got: {err}");
    }

    // ── `.hollow-pack` import validation (issue #36) ──────────────────

    #[test]
    fn validate_accepts_what_we_encode_and_reports_true_dims() {
        // A still and an animation must both round-trip, and the dims must
        // come from the DECODE — a pack manifest never gets to assert them.
        let (still, w, h, _) =
            process_sticker_for_send(&make_cutout_png(300, 200)).expect("process");
        assert_eq!(validate_sticker_blob(&still), Ok((w, h, false)));

        let (anim, aw, ah, _) =
            process_sticker_for_send(&make_test_animated_webp(400, 400)).expect("process");
        assert_eq!(validate_sticker_blob(&anim), Ok((aw, ah, true)));
    }

    #[test]
    fn validate_rejects_non_webp_and_garbage() {
        assert!(validate_sticker_blob(b"not an image").is_err());
        assert!(validate_sticker_blob(&[]).is_err());
        // A PNG is a perfectly good image and still not a sticker blob —
        // accepting one would put un-sanitized bytes on the asset rail.
        assert!(validate_sticker_blob(&make_test_png(64, 64)).is_err());
    }

    #[test]
    fn validate_rejects_oversized_bytes() {
        // Over the AssetKind::Sticker receipt cap: refuse before decoding, so
        // a decompression bomb never gets a decoder pointed at it.
        let mut fake = b"RIFF____WEBP".to_vec();
        fake.resize(524_289, 0);
        let err = validate_sticker_blob(&fake).expect_err("must fail");
        assert!(err.contains("512 KB"), "got: {err}");
    }

    #[test]
    fn a_notification_icon_is_a_centred_square_png_never_upscaled() {
        // Blue sides, green middle third.
        let wide = image::RgbaImage::from_fn(600, 400, |x, _| {
            if (200..400).contains(&x) { image::Rgba([0, 255, 0, 255]) } else { image::Rgba([0, 0, 255, 255]) }
        });
        let mut src = Vec::new();
        wide.write_to(&mut Cursor::new(&mut src), ImageFormat::Png).unwrap();
        let icon = notification_icon(&src).expect("decodes");
        let drawn = image::load_from_memory_with_format(&icon, ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(drawn.dimensions(), (NOTIFICATION_ICON_SIDE, NOTIFICATION_ICON_SIDE));
        let px = |x: u32| drawn.get_pixel(x, NOTIFICATION_ICON_SIDE / 2).0;
        assert!(px(NOTIFICATION_ICON_SIDE / 2)[1] > 200, "the centre is green");
        assert!(px(8)[2] > 200 && px(8)[1] < 60, "the crop's edge is the blue side");
        assert!(px(NOTIFICATION_ICON_SIDE - 8)[2] > 200, "and the other side");

        let small = notification_icon(&make_test_png(64, 48)).expect("decodes");
        let small = image::load_from_memory_with_format(&small, ImageFormat::Png).unwrap();
        assert_eq!((small.width(), small.height()), (48, 48), "a small avatar is never upscaled");

        assert_eq!(notification_icon(b"not an image"), None);
        assert_eq!(notification_icon(&[]), None);
    }

}

/// The format Save as writes, by the extension the person picked.
pub(crate) fn save_format(target: &str) -> Result<ImageFormat, String> {
    match target.to_ascii_lowercase().as_str() {
        "png" => Ok(ImageFormat::Png),
        "jpg" | "jpeg" => Ok(ImageFormat::Jpeg),
        "bmp" => Ok(ImageFormat::Bmp),
        "gif" => Ok(ImageFormat::Gif),
        _ => Err(SAVE_UNSUPPORTED.into()),
    }
}

/// What a person reads when Save as cannot write the format they picked. Every
/// Save sentence avoids a colon and the generic size and time phrases, which
/// `friendlyError` would swap for advice that does not fit.
pub(crate) const SAVE_UNSUPPORTED: &str = "Hollow saves pictures as PNG, JPEG, GIF or WebP. Pick one of those.";
/// A codec failed on bytes the image check passed; its own words go to the log.
pub(crate) const SAVE_FAILED: &str = "Hollow couldn't convert this picture. Save it as WebP instead.";
pub(crate) const SAVE_NO_FRAMES: &str = "This animation has no frames to save.";

/// Longest a Save as conversion runs before it gives up between frames: the
/// time every job on a peer's image gets (`Budget::PEER.max_time`), so a Save
/// holds an image slot no longer than a check does.
pub(crate) const SAVE_MAX_TIME: std::time::Duration = super::image_check::Budget::PEER.max_time;

/// The sentence for an animation the APNG or GIF encoder did not finish by the deadline.
pub(crate) fn save_deadline_error(format: ImageFormat) -> String {
    format!(
        "Turning this animation into a {} ran past {} seconds, so Hollow stopped. Save it as WebP instead.",
        if format == ImageFormat::Gif { "GIF" } else { "PNG" },
        SAVE_MAX_TIME.as_secs()
    )
}

/// The sentence for a still whose decode ran past the deadline: nothing is encoded after it.
pub(crate) fn save_still_deadline_error(format: ImageFormat) -> String {
    let name = match format {
        ImageFormat::Gif => "GIF",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Bmp => "BMP",
        _ => "PNG",
    };
    format!(
        "Turning this picture into a {name} ran past {} seconds, so Hollow stopped. Save it as WebP instead.",
        SAVE_MAX_TIME.as_secs()
    )
}

fn save_failed(detail: &str) -> String {
    hollow_log!("[HOLLOW-FILE] Save as conversion failed: {detail}");
    SAVE_FAILED.into()
}

/// A stored picture (WebP after the send conversion) in `format` for Save as,
/// given up between frames once `deadline` passes.
///
/// An animation stays one where the format can carry it: PNG becomes an APNG,
/// GIF an animated GIF. A first-frame PNG is how a sent APNG came back as a still
/// (#195). JPEG and BMP hold one picture, so they get the first frame.
///
/// The bytes are a peer's: only `image_gate::save_as` calls this, inside an image
/// slot and once the image check passed these exact bytes, so every decode below
/// stays within the receivers' own budgets.
pub(crate) fn convert_for_save(data: &[u8], format: ImageFormat, deadline: std::time::Instant) -> Result<Vec<u8>, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cap = super::image_check::Budget::PEER.max_bytes;
        if save_decodes_frames(data, format) {
            if format == ImageFormat::Gif {
                return encode_saved_gif(data, cap, deadline);
            }
            let frames = count_frames(data, deadline)?;
            if frames > 1 {
                return encode_saved_apng(data, frames, cap, deadline);
            }
        }
        // One decoder call, which cannot stop midway: past the deadline after it,
        // nothing is encoded.
        let img = load_bounded(data).map_err(|e| save_failed(&e))?;
        if std::time::Instant::now() > deadline {
            return Err(save_still_deadline_error(format));
        }
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), format).map_err(|e| save_failed(&e.to_string()))?;
        Ok(buf)
    }))
    .unwrap_or_else(|_| Err(save_failed("the decoder panicked")))
}

/// Whether Save as of `data` in `format` decodes it frame by frame (an animation
/// kept moving as APNG or GIF) rather than as one still: the route its death
/// marks count on (`image_gate::save_key`).
pub(crate) fn save_decodes_frames(data: &[u8], format: ImageFormat) -> bool {
    matches!(format, ImageFormat::Gif | ImageFormat::Png) && is_animated_image(data)
}

/// The frames of an animation: an animated WebP's top-level `ANMF` chunks,
/// counted without a decode; else one decoder pass, since a GIF names no count.
/// A count the decoder later disagrees with fails the APNG writer, never a file
/// whose header and frames differ.
fn count_frames(data: &[u8], deadline: std::time::Instant) -> Result<u32, String> {
    if is_animated_webp(data) {
        let mut at = 12usize;
        let mut n = 0u32;
        while let Some(head) = data.get(at..at.saturating_add(8)) {
            if &head[..4] == b"ANMF" {
                n = n.saturating_add(1);
            }
            let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            at = at.saturating_add(8).saturating_add(size).saturating_add(size & 1);
        }
        return Ok(n);
    }
    let mut n = 0u32;
    for frame in animation_frames(data).map_err(|e| save_failed(&e))? {
        if std::time::Instant::now() > deadline {
            return Err(save_deadline_error(ImageFormat::Png));
        }
        frame.map_err(|e| save_failed(&e.to_string()))?;
        n = n.saturating_add(1);
    }
    Ok(n)
}

/// The sink a Save as conversion writes into. It stops at the largest picture a
/// receiver takes (`image_check::Budget::PEER.max_bytes`): a hostile animation
/// that passes the check can still inflate to a gigabyte of PNG, which the
/// person's app would then hold twice.
struct SaveSink {
    out: Vec<u8>,
    cap: usize,
    full: bool,
}

impl std::io::Write for SaveSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.out.len().saturating_add(buf.len()) > self.cap {
            self.full = true;
            return Err(std::io::Error::other("the saved copy reached its size limit"));
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs one Save as encode into a [`SaveSink`]; a full sink becomes the sentence
/// the person reads, whatever error the encoder made of it.
fn save_into_sink(
    cap: usize,
    encode: impl FnOnce(&mut SaveSink) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let mut sink = SaveSink { out: Vec::new(), cap, full: false };
    let result = encode(&mut sink);
    if sink.full {
        return Err(save_cap_error());
    }
    result.map(|()| sink.out)
}

/// The sentence for a copy that reached the [`SaveSink`] cap.
pub(crate) fn save_cap_error() -> String {
    format!(
        "This animation would pass {} MB as a PNG or GIF. Save it as WebP instead.",
        super::image_check::Budget::PEER.max_bytes / (1024 * 1024)
    )
}

/// An animation re-encoded as an APNG of `frames` full-canvas frames, one frame
/// held at a time. Loops forever, as Hollow plays it.
fn encode_saved_apng(data: &[u8], frames: u32, cap: usize, deadline: std::time::Instant) -> Result<Vec<u8>, String> {
    let fail = |e: png::EncodingError| save_failed(&e.to_string());
    let mut decoded = animation_frames(data).map_err(|e| save_failed(&e))?;
    let first = decoded.next().ok_or_else(|| SAVE_NO_FRAMES.to_string())?;
    let (first, first_ms) = timed_frame(first).map_err(|e| save_failed(&e))?;
    let (w, h) = first.dimensions();
    save_into_sink(cap, |sink| {
        let mut enc = png::Encoder::new(sink, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_animated(frames, 0).map_err(fail)?;
        // More or fewer frames than counted is an error, never a file whose
        // header and frames disagree.
        enc.validate_sequence(true);
        let mut writer = enc.write_header().map_err(fail)?;
        for next in std::iter::once(Ok((first, first_ms))).chain(decoded.map(timed_frame)) {
            if std::time::Instant::now() > deadline {
                return Err(save_deadline_error(ImageFormat::Png));
            }
            let (buf, ms) = next.map_err(|e| save_failed(&e))?;
            if buf.dimensions() != (w, h) {
                return Err(save_failed("frames differ in size"));
            }
            // Milliseconds over a thousandth denominator; past 65.5 s a frame waits 65.5 s.
            writer.set_frame_delay(u16::try_from(ms).unwrap_or(u16::MAX), 1000).map_err(fail)?;
            writer.write_image_data(buf.as_raw()).map_err(fail)?;
        }
        writer.finish().map_err(fail)
    })
}

/// An animation re-encoded as a looping GIF, one frame held at a time.
fn encode_saved_gif(data: &[u8], cap: usize, deadline: std::time::Instant) -> Result<Vec<u8>, String> {
    use image::codecs::gif::{GifEncoder, Repeat};
    let fail = |e: image::ImageError| save_failed(&e.to_string());
    save_into_sink(cap, |sink| {
        // Speed 10: the gif crate's own balance of palette quality and time.
        let mut enc = GifEncoder::new_with_speed(sink, 10);
        enc.set_repeat(Repeat::Infinite).map_err(fail)?;
        for frame in animation_frames(data).map_err(|e| save_failed(&e))? {
            if std::time::Instant::now() > deadline {
                return Err(save_deadline_error(ImageFormat::Gif));
            }
            let (buf, ms) = timed_frame(frame).map_err(|e| save_failed(&e))?;
            let delay = image::Delay::from_numer_denom_ms(ms.unsigned_abs(), 1);
            enc.encode_frame(image::Frame::from_parts(buf, 0, 0, delay)).map_err(fail)?;
        }
        Ok(())
    })
}

/// A person's avatar, stored and rendered edge.
///
/// 512 because the profile card paints 110 LOGICAL pixels, which is 220 physical
/// at 2x before interface scaling, and shop art has to survive every surface
/// Hollow paints it on.
///
/// A CEILING for animated avatars and the pack importer; the still path resizes
/// TO it, because that blob is what old clients and the guest thumb read and a
/// predictable square is worth more there than the last few kilobytes.
pub const AVATAR_DIM: u32 = 512;

/// A server's still icon. Renders far smaller than a profile card and lives
/// base64 INSIDE the CRDT, so every extra kilobyte replicates to every member.
pub const SERVER_ICON_DIM: u32 = 128;

/// A person's banner is 2.5:1 and at most [`BANNER_W`] x [`BANNER_H`], a CEILING
/// rather than a target: upscaling manufactures no detail and multiplies the
/// decoded RGBA every viewer holds while the profile card is open. 2.5:1 is the
/// profile dialog's own 560x224 box.
///
/// The SERVER banner is a different role sharing the word: 3:1 at 960x320,
/// encoded by `process_server_banner_image`.
pub const BANNER_W: u32 = 1200;

/// The height half of the banner ceiling. Written out rather than derived,
/// because 2.5:1 does not divide evenly and a `BANNER_W * 2 / 5` scattered
/// across four files is how the still path and the animated path drift apart.
pub const BANNER_H: u32 = 480;

/// Byte ceiling on an animated avatar or banner, DELIBERATELY equal to
/// `AssetKind::Profile::recv_cap()` and pinned by a test: the wire cap and the
/// authoring limit are one number, so they cannot drift.
pub const MAX_PROFILE_ANIM_BYTES: usize = 2 * 1024 * 1024;

/// Byte ceiling on a person's STILL avatar. Rides the pushed profile blob
/// rather than the pulled rail, so it is far tighter than the animation's.
const MAX_AVATAR_STILL_BYTES: usize = 250_000;

/// Byte ceiling on a person's STILL banner. Wider than the avatar's for the
/// same reason the box is: 1200x480 is five times the pixels of 512x512.
const MAX_BANNER_STILL_BYTES: usize = 400_000;

/// Byte ceiling on a SERVER's still icon, which is base64 INSIDE the CRDT and so
/// replicates to every member. Deliberately unmoved by the profile-art bump.
const MAX_SERVER_ICON_STILL_BYTES: usize = 100_000;

/// Quality rungs a still profile asset walks before it is refused. More than one
/// because at 512x512 and 1200x480 a photographic source overflows often enough
/// that refusing on the first try would read as "Hollow won't take my avatar".
const STILL_QUALITY_LADDER: [f32; 3] = [80.0, 75.0, 70.0];

/// A profile background is 16:10 and its still at most this wide, a CEILING like
/// [`BANNER_W`]. Drawn around a whole card, so larger than a banner.
pub const BACKGROUND_STILL_W: u32 = 1600;

/// Width ceiling of an ANIMATED profile background: 960x600 is what a 1200x480 banner
/// costs a viewer, frame for frame.
pub const BACKGROUND_ANIM_W: u32 = 960;

/// Byte ceiling on a background's still.
pub const MAX_BACKGROUND_STILL_BYTES: usize = 500_000;

/// Decoded-RGBA budget for one animated profile asset (`frames x w x h x 4`).
///
/// What matters for animation is not the stored bytes but what a viewer holds
/// decoded while it plays: a 24-second screen recording at 1200x480 is 548 MB of
/// RGBA against a real animated banner's 30 MB. Refused with an explanation,
/// never silently decimated. Scales with the ceiling, or it bans animation.
const MAX_PROFILE_DECODED_BYTES: usize = 128 * 1024 * 1024;

/// Source-file ceiling for animated profile media. The picker rejects on what we
/// PRODUCE, so this is the one bound left on the input side.
const MAX_PROFILE_SOURCE_BYTES: usize = 16 * 1024 * 1024;

/// Largest centred square of a `(w, h)` canvas, as `(x, y, w, h)`.
fn crop_rect_square(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let side = w.min(h);
    ((w - side) / 2, (h - side) / 2, side, side)
}

/// Largest centred 3:1 region of a `(w, h)` canvas, as `(x, y, w, h)`: the
/// SERVER banner's shape. A person's banner is 2.5:1, see [`crop_rect_5to2`].
fn crop_rect_3to1(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (cw, ch) = if w >= h * 3 {
        (h * 3, h)
    } else {
        (w, (w / 3).max(1))
    };
    ((w - cw) / 2, (h - ch) / 2, cw, ch)
}

/// Largest centred 5:2 (2.5:1) region of a `(w, h)` canvas, as `(x, y, w, h)`.
/// A PERSON's banner shape, matching the 560x224 box the profile dialog paints
/// it in. Integer maths throughout: `2w >= 5h` is "wider than 2.5:1".
fn crop_rect_5to2(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (cw, ch) = if 2 * w >= 5 * h {
        ((h * 5 / 2).max(1), h)
    } else {
        (w, (w * 2 / 5).max(1))
    };
    ((w - cw) / 2, (h - ch) / 2, cw, ch)
}

/// Largest centred 16:10 window of a `(w, h)` canvas.
fn crop_rect_16to10(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (cw, ch) = if 10 * u64::from(w) >= 16 * u64::from(h) {
        ((u64::from(h) * 8 / 5).max(1) as u32, h)
    } else {
        (w, (u64::from(w) * 5 / 8).max(1) as u32)
    };
    ((w - cw) / 2, (h - ch) / 2, cw, ch)
}

/// Shrink `(w, h)` so its longest edge is at most `max_dim`, keeping aspect.
/// NEVER enlarges — a source under the ceiling is handed back untouched.
fn fit_dims(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w.max(h) > max_dim {
        let scale = max_dim as f32 / w.max(h) as f32;
        (
            ((w as f32 * scale).max(1.0)) as u32,
            ((h as f32 * scale).max(1.0)) as u32,
        )
    } else {
        (w, h)
    }
}

/// Process a raw image into a person's avatar: centre-crop square, resize to
/// [`AVATAR_DIM`], encode as WebP under [`MAX_AVATAR_STILL_BYTES`].
pub fn process_avatar_image(data: &[u8]) -> Result<Vec<u8>, String> {
    process_still_square(
        data,
        AVATAR_DIM,
        MAX_AVATAR_STILL_BYTES,
        &STILL_QUALITY_LADDER,
        "Avatar image",
    )
}

/// The SERVER icon still, at [`SERVER_ICON_DIM`].
///
/// Its own entry point rather than an argument on the avatar path: this blob is
/// base64 INSIDE the CRDT, so it keeps a single-encode rule the avatar outgrew.
pub fn process_still_avatar(data: &[u8], dim: u32) -> Result<Vec<u8>, String> {
    process_still_square(
        data,
        dim,
        MAX_SERVER_ICON_STILL_BYTES,
        &[80.0],
        "Avatar image",
    )
}

/// Centre-crop square, resize TO `dim`, and walk `qualities` until the encode
/// fits `max_bytes`.
///
/// The resize is exact rather than a ceiling: this blob is what old clients and
/// the guest thumb read, and a predictable square is worth more there than a few
/// kilobytes. The animated path treats [`AVATAR_DIM`] as a ceiling instead.
fn process_still_square(
    data: &[u8],
    dim: u32,
    max_bytes: usize,
    qualities: &[f32],
    label: &str,
) -> Result<Vec<u8>, String> {
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode image: {e}"))?;

    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }
    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;

    let cropped = img.crop_imm(x, y, side, side);
    // Skip the resample when the crop is already the target: resizing flat art
    // manufactures intermediate colours that cost real bytes.
    let rgba = if side == dim {
        cropped.to_rgba8()
    } else {
        cropped.resize_exact(dim, dim, FilterType::Lanczos3).to_rgba8()
    };

    // Lossy, like the showcase encoders: lossless WebP size is
    // content-dependent, so photographic avatars randomly blew the cap.
    for &quality in qualities {
        let buf = encode_lossy_webp_still(rgba.as_raw(), dim, dim, quality)?;
        if buf.len() <= max_bytes {
            return Ok(buf);
        }
    }

    Err(format!(
        "{label} is too large after processing (over {} KB)",
        max_bytes / 1000
    ))
}

/// Process an IGDB game cover for the showcase board: keep aspect (covers are
/// ~3:4), cap the longest side at 400px, encode as WebP.
pub fn process_showcase_cover(data: &[u8]) -> Result<Vec<u8>, String> {
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode cover: {e}"))?;
    let resized = if img.width().max(img.height()) > 400 {
        img.resize(400, 400, FilterType::Lanczos3)
    } else {
        img
    };
    // Lossy, and alpha survives. NEVER the image crate's lossless WebP: its size
    // is content-dependent, so noisy covers blew the cap and FAILED SILENTLY at
    // authoring while flat cartoon art sailed through.
    let rgba = resized.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let buf = encode_lossy_webp_still(rgba.as_raw(), w, h, 75.0)?;
    if buf.len() > 150_000 {
        return Err("Cover too large after processing (>150KB)".into());
    }
    Ok(buf)
}

/// Process user-uploaded showcase artwork: animated GIFs become animated
/// WebP (Balanced), stills keep their aspect capped at 800px on the longest
/// side. Per-asset ceiling keeps the replicated bundle sane.
pub fn process_showcase_artwork(data: &[u8]) -> Result<Vec<u8>, String> {
    if is_animated_image(data) {
        let (webp, _w, _h) = convert_animation_to_webp(data, WebpQuality::Balanced)?;
        if webp.len() > 600_000 {
            return Err("Animated artwork too large after processing (>600KB)".into());
        }
        return Ok(webp);
    }
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode artwork: {e}"))?;
    let resized = if img.width().max(img.height()) > 800 {
        img.resize(800, 800, FilterType::Lanczos3)
    } else {
        img
    };
    // Lossy for the same reason as covers: lossless WebP size is
    // content-dependent and busts the cap on noisy images.
    let rgba = resized.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let buf = encode_lossy_webp_still(rgba.as_raw(), w, h, 75.0)?;
    if buf.len() > 400_000 {
        return Err("Artwork too large after processing (>400KB)".into());
    }
    Ok(buf)
}

/// Process a raw image into a custom emote (content-addressed WebP):
/// - animated GIF → animated WebP, frames resized to ≤64px, Q=75, ≤256KB;
/// - already-animated WebP → accepted AS-IS under the same cap (the image
///   crate can't re-encode animation; the container/magic + first-frame
///   decode are still verified);
/// - anything else → still ≤64px lossy WebP Q=90, ≤32KB.
///
/// Returns `(webp_bytes, animated)`.
pub fn process_emote_image(data: &[u8]) -> Result<(Vec<u8>, bool), String> {
    const MAX_DIM: u32 = 64;
    const MAX_STILL: usize = 32_000;
    const MAX_ANIMATED: usize = 262_144;

    // GIF or APNG (see `process_avatar_frame` for why APNG cannot fall
    // through to the still path).
    if is_animated_image(data) && !is_animated_webp(data) {
        let timed = decode_animation_frames(data)?;
        let (w, h) = (timed[0].0.width(), timed[0].0.height());
        if w == 0 || h == 0 {
            return Err("Animation has zero dimensions".into());
        }
        let (nw, nh) = fit_dims(w, h, MAX_DIM);
        let scaled = crop_resize_frames(&timed, (0, 0, w, h), nw, nh);
        let webp =
            webp_anim::encode_animation(&scaled, (nw, nh), &webp_anim::AnimParams::art(75.0))?;
        if webp.len() > MAX_ANIMATED {
            return Err("Animated emote too large after processing (>256KB)".into());
        }
        return Ok((webp, true));
    }

    // Animated WebP passthrough (verify container + first-frame decode + cap).
    if data.len() > 20
        && &data[0..4] == b"RIFF"
        && &data[8..12] == b"WEBP"
        && &data[12..16] == b"VP8X"
        && (data[20] & 0x02) != 0
    {
        if data.len() > MAX_ANIMATED {
            return Err("Animated emote too large (>256KB)".into());
        }
        load_bounded(data)
            .map_err(|e| format!("Failed to decode animated WebP: {e}"))?;
        return Ok((data.to_vec(), true));
    }

    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode emote image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }
    let resized = if w.max(h) > MAX_DIM {
        img.resize(MAX_DIM, MAX_DIM, FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let (ew, eh) = (rgba.width(), rgba.height());
    let buf = encode_lossy_webp_still(rgba.as_raw(), ew, eh, 90.0)?;
    if buf.len() > MAX_STILL {
        return Err("Emote too large after processing (>32KB)".into());
    }
    Ok((buf, false))
}

/// Process a raw image into a person's still banner: centre-crop to 2.5:1, then
/// shrink to at most [`BANNER_W`] x [`BANNER_H`], a CEILING never a target.
///
/// Upscaling invents no detail and the resample costs real bytes in a blob that
/// is PUSHED to everyone who syncs with you.
pub fn process_banner_image(data: &[u8]) -> Result<Vec<u8>, String> {
    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode image: {e}"))?;

    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }

    let (x, y, cw, ch) = crop_rect_5to2(w, h);
    let (dw, dh) = fit_dims(cw, ch, BANNER_W);

    let cropped = img.crop_imm(x, y, cw, ch);
    // Skip the resample when the crop already fits — see `crop_resize_frames`.
    let rgba = if (cw, ch) == (dw, dh) {
        cropped.to_rgba8()
    } else {
        cropped.resize_exact(dw, dh, FilterType::Lanczos3).to_rgba8()
    };

    // Lossy for the same reason as avatars/covers: lossless size is
    // content-dependent, so photographic banners randomly failed to upload.
    for &quality in &STILL_QUALITY_LADDER {
        let buf = encode_lossy_webp_still(rgba.as_raw(), dw, dh, quality)?;
        if buf.len() <= MAX_BANNER_STILL_BYTES {
            return Ok(buf);
        }
    }

    Err(format!(
        "Banner image is too large after processing (over {} KB)",
        MAX_BANNER_STILL_BYTES / 1000
    ))
}

/// Process a raw image into a SERVER banner (content-addressed asset,
/// `AssetKind::Banner`): 3:1 center crop → 960x320.
/// - animated GIF → per-frame cropped/resized animated WebP, Q=80, ≤1MB;
/// - already-animated WebP → accepted AS-IS under the 1MB cap (the image
///   crate can't re-encode animation; container magic + first-frame decode
///   are still verified — rendering uses BoxFit.cover, so a non-3:1 source
///   is a visual crop, not an error);
/// - anything else → still 960x320 lossy WebP Q=80, ≤150KB.
///
/// Returns `(webp_bytes, animated)`.
pub fn process_server_banner_image(data: &[u8]) -> Result<(Vec<u8>, bool), String> {
    const BANNER_W: u32 = 960;
    const BANNER_H: u32 = 320;
    const MAX_STILL: usize = 150_000;
    const MAX_ANIMATED: usize = 1_048_576;

    // GIF or APNG (see `process_avatar_frame` for why APNG cannot fall
    // through to the still path).
    if is_animated_image(data) && !is_animated_webp(data) {
        let timed = decode_animation_frames(data)?;
        let (w, h) = (timed[0].0.width(), timed[0].0.height());
        if w == 0 || h == 0 {
            return Err("Animation has zero dimensions".into());
        }
        let crop = crop_rect_3to1(w, h);
        let scaled = crop_resize_frames(&timed, crop, BANNER_W, BANNER_H);
        let webp = webp_anim::encode_animation(
            &scaled,
            (BANNER_W, BANNER_H),
            &webp_anim::AnimParams::art(80.0),
        )?;
        if webp.len() > MAX_ANIMATED {
            return Err("Animated banner too large after processing (>1MB)".into());
        }
        return Ok((webp, true));
    }

    // Animated WebP passthrough (verify container + first-frame decode + cap).
    if data.len() > 20
        && &data[0..4] == b"RIFF"
        && &data[8..12] == b"WEBP"
        && &data[12..16] == b"VP8X"
        && (data[20] & 0x02) != 0
    {
        if data.len() > MAX_ANIMATED {
            return Err("Animated banner too large (>1MB)".into());
        }
        load_bounded(data)
            .map_err(|e| format!("Failed to decode animated WebP: {e}"))?;
        return Ok((data.to_vec(), true));
    }

    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode banner image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }
    let (x, y, cw, ch) = crop_rect_3to1(w, h);
    let cropped = img.crop_imm(x, y, cw, ch);
    let resized = cropped.resize_exact(BANNER_W, BANNER_H, FilterType::Lanczos3);
    let rgba = resized.to_rgba8();
    let buf = encode_lossy_webp_still(rgba.as_raw(), BANNER_W, BANNER_H, 80.0)?;
    if buf.len() > MAX_STILL {
        return Err("Banner image too large after processing (>150KB)".into());
    }
    Ok((buf, false))
}

/// True when the raw bytes are an animated source: a GIF, a WebP whose VP8X
/// header carries the animation flag, or a PNG carrying an `acTL` chunk (APNG).
///
/// Decided from BYTES, never a filename: an extension branch sends animated WebP
/// and APNG through the still cropper, which rasterises them to a frozen frame
/// with no error shown. `isAnimatedImageBytes` in Dart mirrors this exactly.
pub fn is_animated_image(data: &[u8]) -> bool {
    data.starts_with(b"GIF8") || is_animated_webp(data) || is_apng(data)
}

/// True only for a WebP whose VP8X header carries the animation flag.
///
/// Distinct from [`is_animated_image`] on purpose: the passthrough branches ask
/// the narrower "is this ALREADY an animated WebP". The broad question there
/// would put a GIF or an APNG on a rail whose readers all assume WebP.
pub fn is_animated_webp(data: &[u8]) -> bool {
    data.len() > 20
        && &data[0..4] == b"RIFF"
        && &data[8..12] == b"WEBP"
        && &data[12..16] == b"VP8X"
        && (data[20] & 0x02) != 0
}

/// The largest canvas a REMOTE image may declare, per side.
///
/// SECURITY (SHOP-2): a WebP's compressed size says nothing about its decoded
/// size. A 4 MiB file may declare a 16384x16384 canvas, about a gigabyte of RGBA
/// once a decoder believes it. Every ceiling Hollow encodes to is far under it.
///
/// The REMOTE rule only; local authoring is bounded by
/// [`MAX_DECODE_ALLOC_BYTES`], because a 6000x4000 photo is ordinary.
pub(crate) const MAX_DECODE_DIM: u32 = 4096;

/// The largest single allocation ANY decode in this crate may make.
///
/// SECURITY (PROFILE-1): `image::load_from_memory` carries no bound at all; it
/// believes the header and allocates before anything can object, so a few KB
/// claiming 20000x20000 is 1.6 GB. `ImageReader::decode` checks `Limits::reserve`
/// BEFORE that buffer exists, turning the bomb into a refusal.
///
/// An ALLOCATION bound rather than a dimension bound, because the same decoders
/// serve local authoring, where a 6000x4000 RGBA photo (91 MiB) is normal.
pub(crate) const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// Receive ceilings for a peer's profile stills (PROFILE-1). The sender-side
/// caps with generous slack: a receiver has to tolerate an older client's fatter
/// encode without becoming somewhere to park megabytes.
pub(crate) const PROFILE_AVATAR_RECV_MAX_BYTES: usize = 1024 * 1024;
/// Companion of [`PROFILE_AVATAR_RECV_MAX_BYTES`] for the banner still.
pub(crate) const PROFILE_BANNER_RECV_MAX_BYTES: usize = 3 * 1024 * 1024;

fn decode_limits() -> image::Limits {
    // `Limits` is `#[non_exhaustive]`, so it is built and then adjusted.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

/// Decode image bytes under [`MAX_DECODE_ALLOC_BYTES`]. THE decoder for this
/// crate: every call site goes through here, so no path can decode a bomb by
/// forgetting a bound. The error is the underlying one verbatim.
pub(crate) fn load_bounded(data: &[u8]) -> Result<image::DynamicImage, String> {
    without_unwinding(|| {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        reader.limits(decode_limits());
        reader.decode().map_err(|e| e.to_string())
    })
}

/// A decode with any decoder panic turned into an error. `image-webp` 0.2.4 panics on
/// some hostile WebPs (fuzzing, AR-28), and an unwind would end whatever task, event
/// loop included, was decoding a peer's bytes.
pub(crate) fn without_unwinding<T>(decode: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode))
        .unwrap_or_else(|_| Err("the image decoder panicked".into()))
}

/// `(width, height)` if they are inside [`MAX_DECODE_DIM`], else the reason.
fn within_decode_dim(w: u32, h: u32) -> Result<(u32, u32), String> {
    if w == 0 || h == 0 {
        return Err("has zero dimensions".into());
    }
    if w > MAX_DECODE_DIM || h > MAX_DECODE_DIM {
        return Err(format!("declares a {w}x{h} canvas, over the {MAX_DECODE_DIM} ceiling"));
    }
    Ok((w, h))
}

/// Decodes a PEER's small WebP thumbnail in pure Rust and re-encodes it with our
/// own encoder, so the Flutter/Skia codec only ever paints bytes we produced.
///
/// SECURITY (C-FILES-04): blur placeholders, video posters and link-card thumbs
/// render with no tap, so a hostile file must die here (`image-webp` forbids
/// `unsafe`) rather than in the native decoder. `None` when the bytes are not a
/// WebP within `max_dim` per side or do not decode.
pub(crate) fn reencode_peer_thumb(webp: &[u8], max_dim: u32, quality: f32) -> Option<(Vec<u8>, u32, u32)> {
    let (w, h) = webp_header_dimensions(webp)?;
    if w == 0 || h == 0 || w > max_dim || h > max_dim {
        return None;
    }
    let rgba = without_unwinding(|| {
        let mut reader = image::ImageReader::with_format(Cursor::new(webp), ImageFormat::WebP);
        reader.limits(decode_limits());
        reader.decode().map_err(|e| e.to_string())
    })
    .ok()?
    .to_rgba8();
    let (dw, dh) = rgba.dimensions();
    let bytes = encode_lossy_webp_still(rgba.as_raw(), dw, dh, quality).ok()?;
    Some((bytes, dw, dh))
}

/// Longest side a peer thumbnail may declare on its way to Dart: link cards
/// encode at most 800 px, file posters 400.
pub(crate) const PEER_THUMB_MAX_DIM: u32 = 1024;
/// Base64 ceiling before any work: card thumbs ride a 64 KiB message and file
/// thumbs a 48 KiB field.
const PEER_THUMB_MAX_B64_LEN: usize = 192 * 1024;
/// Display-only re-encode, never sent on, so it can afford more than the Q50 the
/// wire uses.
const PEER_THUMB_DISPLAY_QUALITY: f32 = 75.0;
/// Session memo size: a chat page asks for the same thumbs on every load.
const PEER_THUMB_CACHE_MAX: usize = 128;

/// A peer's base64 WebP thumb as Dart may render it: re-encoded by
/// [`reencode_peer_thumb`] with its real `(width, height)`, or `None`.
///
/// THE gate for every thumb crossing the FFI (file blur placeholders, video
/// posters, link-card thumbs). It sits at the crossing rather than at ingest
/// because a card's thumb is inside its author's signature, and a re-served row
/// must carry the signed bytes.
pub(crate) fn peer_thumb_for_display(b64: &str) -> Option<(String, u32, u32)> {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Memo = Mutex<HashMap<[u8; 32], Option<(String, u32, u32)>>>;
    static MEMO: OnceLock<Memo> = OnceLock::new();

    if b64.is_empty() || b64.len() > PEER_THUMB_MAX_B64_LEN {
        return None;
    }
    let key: [u8; 32] = Sha256::digest(b64.as_bytes()).into();
    let memo = MEMO.get_or_init(Default::default);
    if let Some(hit) = memo.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return hit;
    }
    let engine = base64::engine::general_purpose::STANDARD;
    let out = engine
        .decode(b64)
        .ok()
        .and_then(|raw| reencode_peer_thumb(&raw, PEER_THUMB_MAX_DIM, PEER_THUMB_DISPLAY_QUALITY))
        .map(|(webp, w, h)| (engine.encode(webp), w, h));
    if let Ok(mut m) = memo.lock() {
        if m.len() >= PEER_THUMB_CACHE_MAX {
            m.clear();
        }
        m.insert(key, out.clone());
    }
    out
}

/// Longest side of an OS notification's icon: Android draws its large icon at 64 dp
/// (192 px at 3x), desktop toasts smaller.
pub(crate) const NOTIFICATION_ICON_SIDE: u32 = 192;

/// An avatar as an OS notification may carry it: the first frame, centre-cropped to a
/// square of at most [`NOTIFICATION_ICON_SIDE`], encoded by us as PNG, so the OS's own
/// image decoder only ever parses bytes we wrote. `None` when the bytes do not decode.
/// A peer's bytes come here only after `image_gate` passed them.
pub(crate) fn notification_icon(avatar: &[u8]) -> Option<Vec<u8>> {
    use image::ImageEncoder as _;
    let img = load_bounded(avatar).ok()?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    if side == 0 {
        return None;
    }
    let dim = side.min(NOTIFICATION_ICON_SIDE);
    let rgba = square_thumbnail(&img, (w - side) / 2, (h - side) / 2, side, dim);
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(rgba.as_raw(), dim, dim, image::ExtendedColorType::Rgba8)
        .ok()?;
    Some(out)
}

/// The `side` square of `img` at (`x`, `y`), shrunk to `dim` through a view in the
/// decoded pixel type and only then converted to RGBA8: the decode is the only
/// full-size buffer (a 16-bit 4096 px canvas alone is 128 MiB).
fn square_thumbnail(img: &image::DynamicImage, x: u32, y: u32, side: u32, dim: u32) -> image::RgbaImage {
    use image::DynamicImage as D;
    use image::imageops::{crop_imm, thumbnail};
    macro_rules! shrink {
        ($buf:expr) => {
            D::from(thumbnail(&*crop_imm($buf, x, y, side, side), dim, dim)).into_rgba8()
        };
    }
    match img {
        D::ImageRgba8(b) => thumbnail(&*crop_imm(b, x, y, side, side), dim, dim),
        D::ImageRgb8(b) => shrink!(b),
        D::ImageLuma8(b) => shrink!(b),
        D::ImageLumaA8(b) => shrink!(b),
        D::ImageRgb16(b) => shrink!(b),
        D::ImageRgba16(b) => shrink!(b),
        D::ImageLuma16(b) => shrink!(b),
        D::ImageLumaA16(b) => shrink!(b),
        other => thumbnail(&*crop_imm(other, x, y, side, side), dim, dim),
    }
}

/// Side of the avatar thumbnail a friend-request card carries, a ceiling on receive.
pub(crate) const CARD_THUMB_DIM: u32 = 96;
/// Byte ceiling of that thumbnail, on both ends.
pub(crate) const CARD_THUMB_MAX_BYTES: usize = 8 * 1024;

/// Our card thumbnail: the avatar's first frame, square at [`CARD_THUMB_DIM`], under
/// [`CARD_THUMB_MAX_BYTES`]. `None` when no rung of the ladder fits.
pub(crate) fn encode_card_thumb(avatar: &[u8]) -> Option<Vec<u8>> {
    process_still_square(avatar, CARD_THUMB_DIM, CARD_THUMB_MAX_BYTES, &[60.0, 40.0, 20.0], "Card thumb").ok()
}

/// A peer's card thumbnail as we keep and paint it: our own re-encode through
/// [`peer_thumb_for_display`], or `None` for anything over the byte or side ceiling or
/// that does not decode, dropped whole.
pub(crate) fn card_thumb_for_display(b64: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    // A bound on the work before decoding; the byte cap below is the rule.
    if b64.is_empty() || b64.len() > 4 * CARD_THUMB_MAX_BYTES {
        return None;
    }
    let raw = engine.decode(b64).ok()?;
    let (w, h) = webp_header_dimensions(&raw)?;
    if raw.len() > CARD_THUMB_MAX_BYTES || w > CARD_THUMB_DIM || h > CARD_THUMB_DIM {
        return None;
    }
    let (ours, ..) = peer_thumb_for_display(b64)?;
    engine.decode(ours).ok()
}

/// Header-only validation for image bytes that came from a PEER.
///
/// Reads the declared dimensions without decoding a pixel, holds them to
/// [`MAX_DECODE_DIM`], and refuses anything that is not one of the four formats
/// Hollow renders. The `Err` is a fragment logged after "REJECTED ... {what} ".
pub(crate) fn validate_remote_image_header(data: &[u8]) -> Result<(u32, u32), String> {
    // WebP first: it is what the rails carry, and it also covers the ANIMATED
    // container, which libwebp decodes where the image crate's limits never reach.
    if let Some((w, h)) = webp_header_dimensions(data) {
        return within_decode_dim(w, h);
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .map_err(|e| format!("has an unreadable header: {e}"))?;
    match reader.format() {
        Some(image::ImageFormat::Png)
        | Some(image::ImageFormat::Jpeg)
        | Some(image::ImageFormat::Gif)
        | Some(image::ImageFormat::WebP) => {}
        Some(other) => return Err(format!("is a {other:?}, which is not a format we render")),
        None => return Err("is not a recognised image".into()),
    }
    reader.limits(decode_limits());
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("has an unreadable header: {e}"))?;
    within_decode_dim(w, h)
}

/// `(width, height)` read from a WebP's HEADER, without decoding a pixel.
///
/// Parses the first chunk after the 12-byte RIFF/WEBP preamble: `VP8X`, `VP8 `
/// or `VP8L`. `None` means the bytes are not a WebP we can read a size out of,
/// which is itself a reason to refuse them.
pub(crate) fn webp_header_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 20 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return None;
    }
    let fourcc = &data[12..16];
    let payload = data.get(20..)?;
    match fourcc {
        b"VP8X" => {
            // flags(1) + reserved(3) + canvas width-1 (3) + canvas height-1 (3)
            if payload.len() < 10 {
                return None;
            }
            let w = u32::from(payload[4])
                | (u32::from(payload[5]) << 8)
                | (u32::from(payload[6]) << 16);
            let h = u32::from(payload[7])
                | (u32::from(payload[8]) << 8)
                | (u32::from(payload[9]) << 16);
            Some((w + 1, h + 1))
        }
        b"VP8 " => {
            // frame tag(3) + start code 9D 01 2A + width(2) + height(2)
            if payload.len() < 10 {
                return None;
            }
            if payload[3] != 0x9D || payload[4] != 0x01 || payload[5] != 0x2A {
                return None;
            }
            let w = (u16::from(payload[6]) | (u16::from(payload[7]) << 8)) & 0x3FFF;
            let h = (u16::from(payload[8]) | (u16::from(payload[9]) << 8)) & 0x3FFF;
            Some((u32::from(w), u32::from(h)))
        }
        b"VP8L" => {
            // signature 0x2F, then 14 bits width-1, 14 bits height-1, LSB first
            if payload.len() < 5 || payload[0] != 0x2F {
                return None;
            }
            let bits = u32::from(payload[1])
                | (u32::from(payload[2]) << 8)
                | (u32::from(payload[3]) << 16)
                | (u32::from(payload[4]) << 24);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        _ => None,
    }
}

/// True for a PNG that carries an `acTL` (animation control) chunk.
///
/// `acTL` precedes the first `IDAT`, so the scan stops there. Chunks are walked
/// by length rather than searched for the literal bytes, since `acTL` can occur
/// inside compressed pixel data by chance.
fn is_apng(data: &[u8]) -> bool {
    const SIG: usize = 8; // PNG signature
    if data.len() < SIG + 12 || !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut i = SIG;
    // Each chunk: 4-byte length, 4-byte type, payload, 4-byte CRC.
    while i + 8 <= data.len() {
        let len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let kind = &data[i + 4..i + 8];
        if kind == b"acTL" {
            return true;
        }
        // acTL is required to precede IDAT, so anything past here is pixels.
        if kind == b"IEND" || kind == b"IDAT" {
            return false;
        }
        match i.checked_add(12).and_then(|n| n.checked_add(len)) {
            Some(next) => i = next,
            None => return false, // length overflow: malformed
        }
    }
    false
}

/// Validate an ALREADY-ENCODED sticker blob and report its true
/// `(width, height, animated)`. For `.hollow-pack` imports.
///
/// Deliberately does NOT re-encode: a sticker's identity is the SHA-256 of its
/// bytes, so a re-encode mints a different hash and orphans every token already
/// sent against the original.
///
/// That makes this the whole trust boundary for imported bytes: WebP magic, the
/// `AssetKind::Sticker` receipt cap, a real decode, and dimensions read out of
/// the DECODED image rather than from the manifest, which would be a layout bomb.
pub fn validate_sticker_blob(data: &[u8]) -> Result<(u32, u32, bool), String> {
    const MAX_STICKER_BYTES: usize = 524_288; // == AssetKind::Sticker recv_cap
    const MAX_FRAMES: usize = 300;

    if data.len() > MAX_STICKER_BYTES {
        return Err("Sticker is over the 512 KB limit".into());
    }
    if data.len() < 16 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("Sticker is not a WebP image".into());
    }
    // A pack comes from someone else and libwebp decodes it below (AR-28).
    super::image_check::check(data).map_err(|e| format!("Sticker {e}"))?;

    // Everything Hollow emits is an ANMF container even for a still, so the
    // animation decoder is the common path; other producers fall back.
    let (w, h, frames) = match webp_animation::Decoder::new(data) {
        Ok(decoder) => {
            let mut dims: Option<(u32, u32)> = None;
            let mut frames = 0usize;
            for frame in decoder.into_iter() {
                frames += 1;
                if frames > MAX_FRAMES {
                    return Err("Sticker has too many frames".into());
                }
                if dims.is_none() {
                    dims = Some(frame.dimensions());
                }
            }
            let (w, h) = dims.ok_or("Sticker has no frames")?;
            (w, h, frames)
        }
        Err(_) => {
            let img = load_bounded(data)
                .map_err(|e| format!("Sticker failed to decode: {e}"))?;
            (img.width(), img.height(), 1)
        }
    };

    if w == 0 || h == 0 {
        return Err("Sticker has zero dimensions".into());
    }
    // The authoring bound, re-checked: an oversized sticker would render at
    // its own pixels and blow past the chat box.
    if w > 512 || h > 512 {
        return Err("Sticker is over 512px".into());
    }
    Ok((w, h, frames > 1))
}

/// Process an animated source into the ANIMATED server-icon variant
/// (content-addressed asset, `AssetKind::Avatar`): square center crop →
/// 128x128.
/// - animated WebP already at or under 128px → accepted AS-IS under the
///   512KB cap (no second generation of loss, and the content hash survives);
/// - anything else animated (GIF, APNG, an oversized animated WebP) →
///   decoded, centre-cropped square, resized and re-encoded at Q=80, ≤512KB.
///
/// The still companion in `settings["server_avatar"]` comes from
/// `process_avatar_image` (frame 0) — this produces ONLY the animated blob.
pub fn process_server_avatar_anim(data: &[u8]) -> Result<Vec<u8>, String> {
    const ICON_DIM: u32 = 128;
    const MAX_ANIMATED: usize = 524_288;

    // Passed through untouched: re-encoding adds a generation of loss, and a
    // byte-identical blob keeps its content hash across a re-upload.
    if is_animated_webp(data) {
        if data.len() > MAX_ANIMATED {
            return Err("Animated icon too large (>512KB)".into());
        }
        let (w, h) = get_image_dimensions(data)?;
        if w <= ICON_DIM && h <= ICON_DIM {
            return Ok(data.to_vec());
        }
        // Oversized: fall through and re-encode down to ICON_DIM rather than
        // storing a blob every reader then has to downscale at paint time.
    }

    let frames = decode_animation_frames(data)?;
    let (w, h) = (frames[0].0.width(), frames[0].0.height());
    if w == 0 || h == 0 {
        return Err("Animation has zero dimensions".into());
    }
    let scaled = crop_resize_frames(&frames, crop_rect_square(w, h), ICON_DIM, ICON_DIM);
    let webp = webp_anim::encode_animation(
        &scaled,
        (ICON_DIM, ICON_DIM),
        &webp_anim::AnimParams::art(80.0),
    )?;
    if webp.len() > MAX_ANIMATED {
        return Err("Animated icon too large after processing (>512KB)".into());
    }
    Ok(webp)
}

/// Process an animated source into a person's ANIMATED AVATAR plus its STILL
/// companion, returned as `(animated, still)`.
///
/// The animated half is a rail asset PULLED on demand; the still half rides the
/// pushed profile blob, so an old client and the guest thumb still see a face.
/// Square centre crop, [`AVATAR_DIM`] ceiling, ART preset.
pub fn process_user_avatar_anim(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    // Quality first (cheap), then one step down in size — the ladder shape
    // `process_asset_for_send` established.
    const LADDER: [(u32, f32); 4] = [
        (AVATAR_DIM, 85.0),
        (AVATAR_DIM, 80.0),
        (AVATAR_DIM, 75.0),
        (AVATAR_DIM * 3 / 4, 80.0),
    ];
    process_profile_anim(
        data,
        crop_rect_square,
        &LADDER,
        MAX_AVATAR_STILL_BYTES,
        "avatar",
    )
}

/// Process an animated source into a person's ANIMATED BANNER plus its STILL
/// companion, returned as `(animated, still)`. 2.5:1 centre crop,
/// [`BANNER_W`] x [`BANNER_H`] CEILING, ART preset.
///
/// The ceiling is load-bearing: a 300x120 source stays 300x120, because
/// upscaling multiplies the decoded RGBA every viewer holds for detail that is
/// not in the file. The fallback rung is three quarters of it, so still 2.5:1.
pub fn process_user_banner_anim(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    const LADDER: [(u32, f32); 4] = [
        (BANNER_W, 85.0),
        (BANNER_W, 80.0),
        (BANNER_W, 75.0),
        (BANNER_W * 3 / 4, 80.0),
    ];
    process_profile_anim(
        data,
        crop_rect_5to2,
        &LADDER,
        MAX_BANNER_STILL_BYTES,
        "banner",
    )
}

/// Process a picked image into a profile BACKGROUND (#187), returned as `(still,
/// animation)`: a 16:10 centre crop within [`BACKGROUND_STILL_W`], and for a source that
/// moves its animation within [`BACKGROUND_ANIM_W`]. Both ride the asset rail.
pub fn process_profile_background(data: &[u8]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    if data.len() > MAX_PROFILE_SOURCE_BYTES {
        return Err("That background file is too big to convert (16MB max)".into());
    }
    if is_animated_image(data) {
        const LADDER: [(u32, f32); 4] = [
            (BACKGROUND_ANIM_W, 85.0),
            (BACKGROUND_ANIM_W, 80.0),
            (BACKGROUND_ANIM_W, 75.0),
            (BACKGROUND_ANIM_W * 3 / 4, 80.0),
        ];
        let (animation, still) =
            process_profile_anim(data, crop_rect_16to10, &LADDER, MAX_BACKGROUND_STILL_BYTES, "background")?;
        return Ok((still, Some(animation)));
    }
    let img = load_bounded(data).map_err(|e| format!("Failed to decode image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }
    let (x, y, cw, ch) = crop_rect_16to10(w, h);
    let frame = [(img.crop_imm(x, y, cw, ch).to_rgba8(), 0)];
    // Quality first, then size: a detailed photo fills the cap at full width.
    for (ceiling, quality) in [
        (BACKGROUND_STILL_W, 80.0),
        (BACKGROUND_STILL_W, 75.0),
        (BACKGROUND_STILL_W, 70.0),
        (BACKGROUND_STILL_W * 3 / 4, 75.0),
        (BACKGROUND_STILL_W / 2, 75.0),
    ] {
        let (dw, dh) = fit_dims(cw, ch, ceiling);
        let sized = crop_resize_frames(&frame, (0, 0, cw, ch), dw, dh);
        let still = encode_lossy_webp_still(sized[0].0.as_raw(), dw, dh, quality)?;
        if still.len() <= MAX_BACKGROUND_STILL_BYTES {
            return Ok((still, None));
        }
    }
    Err("That picture is too detailed for a background. Try a simpler one".into())
}

/// Whether a background blob someone else made stays within what we author, for the part
/// it is named as: a still that does not move, or an animation. Read from the container
/// alone, before anything paints it. SECURITY: the rail checks bytes, not frames or
/// canvas; an owner picks what a card costs its viewers only within this budget.
pub(crate) fn received_background_fits(data: &[u8], animation: bool) -> bool {
    if animation {
        is_animated_webp(data) && webp_fits(data, MAX_PROFILE_ANIM_BYTES, BACKGROUND_ANIM_W, MAX_PROFILE_DECODED_BYTES)
    } else {
        !is_animated_image(data)
            && webp_fits(data, MAX_BACKGROUND_STILL_BYTES, BACKGROUND_STILL_W, MAX_PROFILE_DECODED_BYTES)
    }
}

/// The one animated path behind the profile media kinds: decode ONCE, crop
/// every frame at native resolution, walk a `(ceiling, quality)` ladder until
/// the encode fits [`MAX_PROFILE_ANIM_BYTES`], and encode frame 0 as the still
/// companion off the same decode.
///
/// Deliberately NO animated-WebP passthrough, unlike the server-icon path: the
/// crop, the never-upscale ceiling and the RGBA guard all need real dimensions
/// and a real frame count. The still comes from decoded frame 0 because
/// `image::load_from_memory` reports alpha 255 for an ANMF WebP, which would
/// quietly matte a cut-out avatar onto black.
fn process_profile_anim(
    data: &[u8],
    crop: fn(u32, u32) -> (u32, u32, u32, u32),
    ladder: &[(u32, f32)],
    max_still_bytes: usize,
    label: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    // Reject an absurd source before opening it. The picker no longer caps on
    // SOURCE bytes, so this is what keeps "pick a file" bounded.
    if data.len() > MAX_PROFILE_SOURCE_BYTES {
        return Err(format!("That {label} file is too big to convert (16MB max)"));
    }
    let frames = decode_animation_frames(data)?;
    let (w, h) = (frames[0].0.width(), frames[0].0.height());
    if w == 0 || h == 0 {
        return Err("Animation has zero dimensions".into());
    }
    let (cx, cy, cw, ch) = crop(w, h);

    // Rung 0's dimensions ARE the ceiling, so the still is encoded there and
    // stays full size even when the animation had to step down to fit.
    let (sw, sh) = fit_dims(cw, ch, ladder[0].0);
    let still_frames = crop_resize_frames(&frames[..1], (cx, cy, cw, ch), sw, sh);
    let mut still: Option<Vec<u8>> = None;
    for &quality in &STILL_QUALITY_LADDER {
        let buf = encode_lossy_webp_still(still_frames[0].0.as_raw(), sw, sh, quality)?;
        if buf.len() <= max_still_bytes {
            still = Some(buf);
            break;
        }
    }
    let Some(still) = still else {
        return Err(format!("{label} is too detailed to store as a still"));
    };

    // Refuse on the ceiling only: later rungs are smaller, and advice sized off
    // the ceiling stays honest about how long an animation fits.
    let per_frame = sw as usize * sh as usize * 4;
    let budget_frames = (MAX_PROFILE_DECODED_BYTES / per_frame.max(1)).max(1);
    if frames.len() > budget_frames {
        let total_ms: i64 = frames.iter().map(|(_, ms)| *ms as i64).sum();
        let fits_s = (total_ms * budget_frames as i64) / (frames.len() as i64 * 1000).max(1);
        return Err(format!(
            "Animated {label} is too long: about {fits_s}s fits at {sw}x{sh}"
        ));
    }

    // The first rungs share the ceiling and drop only quality, so frames are
    // cropped once: re-cropping 160 frames per rung is wall-clock the author waits.
    let mut scaled: Vec<(image::RgbaImage, i32)> = Vec::new();
    let mut scaled_dims = (0u32, 0u32);
    for &(ceiling, quality) in ladder {
        // A ceiling, not a target: `fit_dims` only shrinks, and
        // `crop_resize_frames` skips the resample when the crop already equals it.
        let (dw, dh) = fit_dims(cw, ch, ceiling);
        if scaled_dims != (dw, dh) {
            scaled = crop_resize_frames(&frames, (cx, cy, cw, ch), dw, dh);
            scaled_dims = (dw, dh);
        }
        let webp = encode_animation_frames(&scaled, (dw, dh), quality)?;
        if webp.len() <= MAX_PROFILE_ANIM_BYTES {
            return Ok((webp, still));
        }
    }
    Err(format!(
        "Animated {label} is too large after conversion (over {} MB)",
        MAX_PROFILE_ANIM_BYTES / (1024 * 1024)
    ))
}

/// Longest side of a stream overlay image: a ceiling, never a target.
pub const OVERLAY_DIM: u32 = 512;

/// Largest stream overlay image we produce, and the most we take from an answer:
/// one number, so the two cannot drift apart.
pub const MAX_OVERLAY_IMAGE_BYTES: usize = 2 * 1024 * 1024;

/// Decoded-RGBA budget for one overlay animation (`frames x w x h x 4`), what OBS
/// holds while it plays. Refused with advice, never decimated.
const MAX_OVERLAY_DECODED_BYTES: usize = 128 * 1024 * 1024;

/// Whether an overlay image someone sent us stays within what we author: a WebP of
/// at most [`MAX_OVERLAY_IMAGE_BYTES`], its canvas within [`OVERLAY_DIM`], and its
/// frames at that canvas within [`MAX_OVERLAY_DECODED_BYTES`]. Read from the
/// container alone, before anything decodes it.
pub(crate) fn received_overlay_image_fits(data: &[u8]) -> bool {
    webp_fits(data, MAX_OVERLAY_IMAGE_BYTES, OVERLAY_DIM, MAX_OVERLAY_DECODED_BYTES)
}

/// A WebP of at most `max_bytes`, its canvas within `max_side`, its frames at that canvas
/// within `max_decoded` bytes of RGBA, by its container.
fn webp_fits(data: &[u8], max_bytes: usize, max_side: u32, max_decoded: usize) -> bool {
    if data.len() > max_bytes {
        return false;
    }
    let Some((w, h)) = webp_header_dimensions(data) else { return false };
    if w == 0 || h == 0 || w.max(h) > max_side {
        return false;
    }
    let frames = if is_animated_webp(data) {
        match webp_anmf_count(data) {
            Some(n) if n > 0 => n,
            _ => return false,
        }
    } else {
        1
    };
    frames.saturating_mul(w as usize * h as usize * 4) <= max_decoded
}

/// The animation frames (`ANMF` chunks) of a WebP container; `None` when a chunk
/// runs past the RIFF body, since a decoder would read that tail differently.
fn webp_anmf_count(data: &[u8]) -> Option<usize> {
    let body = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?) as usize;
    let end = body.checked_add(8)?;
    if end > data.len() {
        return None;
    }
    let (mut at, mut frames) = (12usize, 0usize);
    while at + 8 <= end {
        let size = u32::from_le_bytes(data[at + 4..at + 8].try_into().ok()?) as usize;
        let chunk_end = (at + 8).checked_add(size)?;
        if chunk_end > end {
            return None;
        }
        if &data[at..at + 4] == b"ANMF" {
            frames += 1;
        }
        at = chunk_end + (size & 1);
    }
    Some(frames)
}

/// Process a picked image (PNG, JPEG, GIF, WebP, APNG) into a stream overlay look
/// image: any aspect ratio (PNGtuber art is often tall), the longest side capped at
/// [`OVERLAY_DIM`] and never enlarged, at most [`MAX_OVERLAY_IMAGE_BYTES`].
///
/// Returns `(webp, width, height, animated)`. A one-frame animation becomes a still.
pub fn process_overlay_image(data: &[u8]) -> Result<(Vec<u8>, u32, u32, bool), String> {
    if data.len() > MAX_PROFILE_SOURCE_BYTES {
        return Err("That image file is too big to convert (16MB max)".into());
    }
    let frames = if is_animated_image(data) {
        decode_animation_frames(data)?
    } else {
        let img = load_bounded(data).map_err(|e| format!("Failed to decode image: {e}"))?;
        vec![(img.to_rgba8(), 100)]
    };
    let (w, h) = (frames[0].0.width(), frames[0].0.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }
    let (dw, dh) = fit_dims(w, h, OVERLAY_DIM);
    if frames.len() == 1 {
        let still = crop_resize_frames(&frames, (0, 0, w, h), dw, dh);
        for quality in [90.0, 85.0, 80.0, 75.0] {
            let webp = encode_lossy_webp_still(still[0].0.as_raw(), dw, dh, quality)?;
            if webp.len() <= MAX_OVERLAY_IMAGE_BYTES {
                return Ok((webp, dw, dh, false));
            }
        }
        return Err("Image is too detailed to store (over 2 MB)".into());
    }
    let per_frame = dw as usize * dh as usize * 4;
    let budget_frames = (MAX_OVERLAY_DECODED_BYTES / per_frame.max(1)).max(1);
    if frames.len() > budget_frames {
        let total_ms: i64 = frames.iter().map(|(_, ms)| *ms as i64).sum();
        let fits_s = (total_ms * budget_frames as i64) / (frames.len() as i64 * 1000).max(1);
        return Err(format!("Animation is too long: about {fits_s}s fits at {dw}x{dh}"));
    }
    let mut scaled: Vec<(image::RgbaImage, i32)> = Vec::new();
    let mut scaled_dims = (0u32, 0u32);
    for (ceiling, quality) in [(OVERLAY_DIM, 85.0), (OVERLAY_DIM, 80.0), (OVERLAY_DIM, 75.0), (OVERLAY_DIM * 3 / 4, 80.0)] {
        let (sw, sh) = fit_dims(w, h, ceiling);
        if scaled_dims != (sw, sh) {
            scaled = crop_resize_frames(&frames, (0, 0, w, h), sw, sh);
            scaled_dims = (sw, sh);
        }
        let webp = encode_animation_frames(&scaled, (sw, sh), quality)?;
        if webp.len() <= MAX_OVERLAY_IMAGE_BYTES {
            return Ok((webp, sw, sh, true));
        }
    }
    Err(format!(
        "Animation is too large after conversion (over {} MB)",
        MAX_OVERLAY_IMAGE_BYTES / (1024 * 1024)
    ))
}

/// Encode pre-sized RGBA frames (frame, duration-ms) as a lossy animated WebP
/// at the ART preset — every caller is user-uploaded artwork.
fn encode_animation_frames(
    frames: &[(image::RgbaImage, i32)],
    dims: (u32, u32),
    quality: f32,
) -> Result<Vec<u8>, String> {
    webp_anim::encode_animation(frames, dims, &webp_anim::AnimParams::art(quality))
}

/// Process a picked GIF (downloaded from the GIF proxy's `full` variant) into
/// the send format: ≤480px animated WebP, ≤2 MB (== `AssetKind::Gif` receipt
/// cap).
///
/// Returns `(webp_bytes, width, height, animated)` of the encoded asset.
pub fn process_gif_for_send(data: &[u8]) -> Result<(Vec<u8>, u32, u32, bool), String> {
    // Quality drops first (cheap wins), then dimensions.
    const LADDER: [(u32, f32); 4] = [(480, 80.0), (480, 65.0), (400, 55.0), (320, 45.0)];
    process_asset_for_send(data, 480, 2_097_152, &LADDER, "GIF")
}

/// Process a sticker (a user upload, or a Klipy sticker's source) into the send
/// format: 512px animated WebP at most, 512 KB (== the `AssetKind::Sticker`
/// receipt cap). Returns `(webp_bytes, width, height, animated)`.
///
/// The ladder starts at Q85 rather than lower: a sticker IS the message, and is
/// usually flat art that compresses well.
///
/// TRANSPARENCY SURVIVES and that is load-bearing, a cut-out matted onto black
/// is a visible defect. One trap when verifying it: every asset this module
/// emits is an ANMF container even for a still, and the `image` crate reports
/// alpha 255 for those, so check alpha with `webp_animation::Decoder`.
pub fn process_sticker_for_send(data: &[u8]) -> Result<(Vec<u8>, u32, u32, bool), String> {
    const LADDER: [(u32, f32); 5] = [
        (512, 85.0),
        (512, 70.0),
        (448, 60.0),
        (384, 50.0),
        (320, 45.0),
    ];
    process_asset_for_send(data, 512, 524_288, &LADDER, "Sticker")
}

/// Shared transcode for the block-rendered asset kinds (GIFs, stickers).
///
/// NO animated-WebP passthrough here, unlike the emote and icon paths: these
/// sources routinely exceed both bounds, and re-encoding at authoring IS the
/// sanitization step. Frames are resized DURING decode, so source-resolution
/// frames are never all held at once. `label` names the kind in the error
/// message the user reads.
fn process_asset_for_send(
    data: &[u8],
    max_dim: u32,
    max_bytes: usize,
    ladder: &[(u32, f32)],
    label: &str,
) -> Result<(Vec<u8>, u32, u32, bool), String> {
    const MAX_FRAMES: usize = 300;

    let mut frames: Vec<(image::RgbaImage, i32)> = Vec::new();
    let mut target: Option<(u32, u32)> = None;

    if data.starts_with(b"GIF8") {
        let decoder = GifDecoder::new(Cursor::new(data))
            .map_err(|e| format!("Failed to decode GIF: {e}"))?;
        for frame in decoder.into_frames() {
            let frame = frame.map_err(|e| format!("Failed to decode GIF frame: {e}"))?;
            if frames.len() >= MAX_FRAMES {
                return Err(format!("{label} is too long to send"));
            }
            let (w, h) = (frame.buffer().width(), frame.buffer().height());
            if w == 0 || h == 0 {
                return Err("GIF has zero dimensions".into());
            }
            let (nw, nh) = *target.get_or_insert_with(|| fit_dims(w, h, max_dim));
            let rgba = if (w, h) != (nw, nh) {
                image::imageops::resize(frame.buffer(), nw, nh, FilterType::Lanczos3)
            } else {
                frame.buffer().clone()
            };
            let delay: std::time::Duration = frame.delay().into();
            let delay_ms = delay.as_millis() as i32;
            frames.push((rgba, if delay_ms < 20 { 100 } else { delay_ms }));
        }
    } else if is_animated_webp(data) {
        let decoder = webp_animation::Decoder::new(data)
            .map_err(|e| format!("Failed to decode animated WebP: {e:?}"))?;
        // Decoder timestamps are cumulative end-of-frame times.
        let mut prev_ts: i32 = 0;
        for frame in decoder.into_iter() {
            if frames.len() >= MAX_FRAMES {
                return Err(format!("{label} is too long to send"));
            }
            let (w, h) = frame.dimensions();
            if w == 0 || h == 0 {
                return Err("Animated WebP has zero dimensions".into());
            }
            let src = image::RgbaImage::from_raw(w, h, frame.data().to_vec())
                .ok_or("Animated WebP frame has unexpected size")?;
            let (nw, nh) = *target.get_or_insert_with(|| fit_dims(w, h, max_dim));
            let rgba = if (w, h) != (nw, nh) {
                image::imageops::resize(&src, nw, nh, FilterType::Lanczos3)
            } else {
                src
            };
            let duration_ms = (frame.timestamp() - prev_ts).max(1);
            prev_ts = frame.timestamp();
            frames.push((rgba, duration_ms));
        }
    } else if is_animated_image(data) {
        // APNG. Not folded into the branches above: they stream and resize as
        // they go, while APNG comes back from the shared decoder as whole frames.
        let decoded = decode_animation_frames(data)?;
        if decoded.len() > MAX_FRAMES {
            return Err(format!("{label} is too long to send"));
        }
        let (w, h) = (decoded[0].0.width(), decoded[0].0.height());
        if w == 0 || h == 0 {
            return Err("APNG has zero dimensions".into());
        }
        let (nw, nh) = fit_dims(w, h, max_dim);
        frames = crop_resize_frames(&decoded, (0, 0, w, h), nw, nh);
    } else {
        // Still source (e.g. a still WebP full variant) — single-frame asset.
        let img = load_bounded(data)
            .map_err(|e| format!("Failed to decode image: {e}"))?;
        let (w, h) = (img.width(), img.height());
        if w == 0 || h == 0 {
            return Err("Image has zero dimensions".into());
        }
        let (nw, nh) = fit_dims(w, h, max_dim);
        let resized = if (w, h) != (nw, nh) {
            img.resize_exact(nw, nh, FilterType::Lanczos3)
        } else {
            img
        };
        frames.push((resized.to_rgba8(), 0));
    }

    if frames.is_empty() {
        return Err(format!("{label} has no frames"));
    }
    let animated = frames.len() > 1;
    let (base_w, base_h) = (frames[0].0.width(), frames[0].0.height());

    for &(rung_dim, quality) in ladder {
        let (nw, nh) = fit_dims(base_w, base_h, rung_dim);
        let scaled;
        let attempt: &[(image::RgbaImage, i32)] = if (nw, nh) != (base_w, base_h) {
            scaled = frames
                .iter()
                .map(|(f, d)| (image::imageops::resize(f, nw, nh, FilterType::Lanczos3), *d))
                .collect::<Vec<_>>();
            &scaled
        } else {
            &frames
        };
        let bytes = if animated {
            encode_animation_frames(attempt, (nw, nh), quality)?
        } else {
            encode_lossy_webp_still(attempt[0].0.as_raw(), nw, nh, quality)?
        };
        if bytes.len() <= max_bytes {
            return Ok((bytes, nw, nh, animated));
        }
    }
    Err(format!(
        "{label} is too large to send even after conversion"
    ))
}


// ── Avatar frames (issue #54) ─────────────────────────────────────────

/// Frame art is square and at most 512x512, the same box an avatar is stored in:
/// a CEILING, never a resize target, so a 128x128 frame stays legal and every
/// `.hollowpack` already in the world keeps working.
pub const FRAME_DIM: u32 = 512;
/// `AssetKind::Frame` receipt cap, equal to it by construction (a test pins it).
/// Below the profile rail's 2 MB: a frame decorates every avatar you have seen.
const MAX_FRAME_ANIMATED_BYTES: usize = 1024 * 1024;
/// Stills are held to a quarter of that — there is no animation to pay for.
const MAX_FRAME_STILL_BYTES: usize = 262_144;
/// Rungs the frame encoder walks before refusing: (side in thousandths of the
/// source's own square, itself capped at [`FRAME_DIM`]; quality). Sides are
/// relative to the SOURCE: rungs below the ceiling never shrank a 224 px source,
/// so a busy animation only dropped quality from 80 to 75 and failed (#196).
const FRAME_LADDER: [(u32, f32); 6] = [
    (1000, 80.0),
    (1000, 65.0),
    (750, 65.0),
    (750, 50.0),
    (500, 50.0),
    (500, 40.0),
];
/// No rung shrinks a frame below this side (a smaller source keeps its own).
/// Frames are authored down to 128 px and stay legal there; under it the art
/// blurs on the profile card, which paints the frame box at about 147 px.
const FRAME_MIN_SIDE: u32 = 128;

/// The side a [`FRAME_LADDER`] rung encodes a `side` px square at: at most the
/// source and [`FRAME_DIM`], at least [`FRAME_MIN_SIDE`] unless the source is smaller.
fn frame_rung_side(side: u32, per_mille: u32) -> u32 {
    let top = side.min(FRAME_DIM);
    let scaled = u32::try_from(u64::from(top) * u64::from(per_mille) / 1000).unwrap_or(top);
    scaled.max(FRAME_MIN_SIDE).min(top)
}
/// Diameter of the centre disc the transparency gate samples, as a fraction of
/// the frame box. The avatar fills the middle 75%, so a 42% disc sits inside it:
/// art may cross the avatar's EDGES, only a blocked middle is refused.
const FRAME_HOLE_DIAMETER: f32 = 0.42;
/// Refuse when more than this fraction of the sampled disc is opaque, averaged
/// over every frame. Averaging is deliberate: a bird crossing the middle for
/// three frames of thirty is fine, a permanent blob is not.
const FRAME_HOLE_MAX_OPAQUE: f32 = 0.40;
/// Alpha at or above this counts as "you cannot see the avatar here".
const FRAME_HOLE_OPAQUE_ALPHA: u8 = 128;

/// Fraction of the centre disc of `img` that is opaque.
fn frame_centre_opacity(img: &image::RgbaImage) -> f32 {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let radius = w.min(h) * FRAME_HOLE_DIAMETER / 2.0;
    let (cx, cy) = (w / 2.0, h / 2.0);
    let r2 = radius * radius;
    let mut sampled = 0u32;
    let mut opaque = 0u32;
    for (x, y, px) in img.enumerate_pixels() {
        let dx = x as f32 + 0.5 - cx;
        let dy = y as f32 + 0.5 - cy;
        if dx * dx + dy * dy > r2 {
            continue;
        }
        sampled += 1;
        if px.0[3] >= FRAME_HOLE_OPAQUE_ALPHA {
            opaque += 1;
        }
    }
    if sampled == 0 {
        return 0.0;
    }
    opaque as f32 / sampled as f32
}

/// The message a frame with a blocked middle is refused with. Sentence case,
/// no em dashes (user-visible copy rule).
fn frame_hole_error() -> String {
    "The middle of a frame has to be transparent so your avatar shows through".into()
}

/// Why an animated frame was refused once every ladder rung stayed over the cap:
/// what limits it and what to change. Dart shows a Rust sentence word for word
/// unless it names a generic size phrase ("too large"), which would replace it
/// with "Try something smaller", the advice that told nobody what to shrink (#196).
fn frame_anim_over_cap_error() -> String {
    format!(
        "This animation is still over {} MB after Hollow shrinks it. Try a shorter one, or one with fewer colours.",
        MAX_FRAME_ANIMATED_BYTES / (1024 * 1024)
    )
}

/// The still frame's twin of [`frame_anim_over_cap_error`].
fn frame_still_over_cap_error() -> String {
    format!(
        "This picture is still over {} KB after Hollow shrinks it. Try one with fewer colours or less fine detail.",
        MAX_FRAME_STILL_BYTES / 1024
    )
}

/// Re-apply the see-through-centre gate to ALREADY-ENCODED frame bytes.
///
/// A frame that arrives as bytes (a `.hollowpack`) never went through
/// `process_avatar_frame`, so the gate is re-run against the blob itself or a
/// hand-built pack could ship a frame that hides the avatar it decorates.
///
/// Does NOT re-encode: a frame's identity is the SHA-256 of its bytes, and a
/// second generation would mint a different hash (`validate_sticker_blob`).
pub fn validate_frame_centre(data: &[u8]) -> Result<(), String> {
    if is_animated_webp(data) {
        let decoder = webp_animation::Decoder::new(data)
            .map_err(|e| format!("Failed to decode animated frame: {e}"))?;
        let mut count = 0u32;
        let mut opacity_sum = 0.0f32;
        for frame in decoder.into_iter() {
            let (fw, fh) = frame.dimensions();
            if fw == 0 || fh == 0 {
                return Err("Animated frame has zero dimensions".into());
            }
            let rgba = image::RgbaImage::from_raw(fw, fh, frame.data().to_vec())
                .ok_or("Animated frame has a malformed pixel buffer")?;
            opacity_sum += frame_centre_opacity(&rgba);
            count += 1;
            if count > 300 {
                return Err("Animated frame has too many frames".into());
            }
        }
        if count == 0 {
            return Err("Animated frame has no frames".into());
        }
        // Averaged over frames, exactly as the encoder does: a bird crossing the
        // middle for three frames of thirty is fine, a permanent blob is not.
        if opacity_sum / count as f32 > FRAME_HOLE_MAX_OPAQUE {
            return Err(frame_hole_error());
        }
        return Ok(());
    }

    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode frame: {e}"))?
        .to_rgba8();
    if img.width() == 0 || img.height() == 0 {
        return Err("Frame has zero dimensions".into());
    }
    if frame_centre_opacity(&img) > FRAME_HOLE_MAX_OPAQUE {
        return Err(frame_hole_error());
    }
    Ok(())
}

/// Largest centred square of a (w, h) canvas.
fn frame_crop_rect(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let side = w.min(h);
    ((w - side) / 2, (h - side) / 2, side, side)
}

/// Process a user-picked image into an AVATAR FRAME blob (`AssetKind::Frame`):
/// square centre crop, shrunk to at most [`FRAME_DIM`], animated WebP for
/// animated input and a still lossy WebP otherwise. Returns `(bytes, animated)`.
///
/// [`FRAME_DIM`] is a CEILING, not a resize target: upscaling invents no detail
/// and multiplies the decoded RGBA every viewer holds for a decoration painted
/// at avatar size.
///
/// Frames paint IN FRONT of the avatar, so the centre of the box must be
/// see-through or the decoration hides what it decorates. See
/// [`frame_centre_opacity`].
pub fn process_avatar_frame(data: &[u8]) -> Result<(Vec<u8>, bool), String> {
    // GIF or APNG. Steam serves animated frames as APNG, and the still path
    // would flatten them silently: a frozen frame still uploads "successfully".
    if is_animated_image(data) && !is_animated_webp(data) {
        return encode_frame_animation(&decode_animation_frames(data)?);
    }

    // Rides as-is, so there is no second generation of loss and the content hash
    // survives a re-upload. The container is still verified and every frame is
    // decoded for the transparency gate.
    if is_animated_webp(data) {
        let decoder = webp_animation::Decoder::new(data)
            .map_err(|e| format!("Failed to decode animated WebP: {e}"))?;
        let mut frames: Vec<(image::RgbaImage, i32)> = Vec::new();
        let mut prev_ts: i32 = 0;
        // Same running RGBA budget `decode_animation_frames` keeps: a compact
        // source can decode to orders of magnitude more than its file size.
        let mut decoded = 0usize;
        for frame in decoder.into_iter() {
            let (fw, fh) = frame.dimensions();
            if fw == 0 || fh == 0 {
                return Err("Animated frame has zero dimensions".into());
            }
            decoded += fw as usize * fh as usize * 4;
            if decoded > MAX_DECODE_RGBA_BYTES {
                return Err("Animation is too large to decode".into());
            }
            let rgba = image::RgbaImage::from_raw(fw, fh, frame.data().to_vec())
                .ok_or("Animated frame has a malformed pixel buffer")?;
            if frames.len() >= 300 {
                return Err("Animated frame has too many frames".into());
            }
            let duration_ms = (frame.timestamp() - prev_ts).max(1);
            prev_ts = frame.timestamp();
            frames.push((rgba, duration_ms));
        }
        if frames.is_empty() {
            return Err("Animated frame has no frames".into());
        }
        let (w, h) = (frames[0].0.width(), frames[0].0.height());
        let passes_through = w == h && w <= FRAME_DIM && data.len() <= MAX_FRAME_ANIMATED_BYTES;
        if passes_through {
            let opacity_sum: f32 = frames.iter().map(|(f, _)| frame_centre_opacity(f)).sum();
            if opacity_sum / frames.len() as f32 > FRAME_HOLE_MAX_OPAQUE {
                return Err(frame_hole_error());
            }
            return Ok((data.to_vec(), true));
        }
        // Not square, over the ceiling, or over the cap: crop and re-encode
        // rather than store a blob the importer would refuse.
        return encode_frame_animation(&frames);
    }

    let img = load_bounded(data)
        .map_err(|e| format!("Failed to decode image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("Image has zero dimensions".into());
    }
    let (x, y, cw, ch) = frame_crop_rect(w, h);
    let cropped = img.crop_imm(x, y, cw, ch);
    // The first rungs share the ceiling and drop only quality, so the scaled
    // pixels (and the transparency gate over them) are computed once per size.
    let mut rgba = image::RgbaImage::new(1, 1);
    let mut rgba_dims = (0u32, 0u32);
    for &(per_mille, quality) in &FRAME_LADDER {
        let side = frame_rung_side(cw, per_mille);
        let (dw, dh) = (side, side);
        if rgba_dims != (dw, dh) {
            // A ceiling, not a target: skip the resample when the crop already
            // fits, exactly as `crop_resize_frames` does.
            rgba = if (cw, ch) == (dw, dh) {
                cropped.to_rgba8()
            } else {
                cropped
                    .resize_exact(dw, dh, FilterType::Lanczos3)
                    .to_rgba8()
            };
            rgba_dims = (dw, dh);
            if frame_centre_opacity(&rgba) > FRAME_HOLE_MAX_OPAQUE {
                return Err(frame_hole_error());
            }
        }
        let buf = encode_lossy_webp_still(rgba.as_raw(), dw, dh, quality)?;
        if buf.len() <= MAX_FRAME_STILL_BYTES {
            return Ok((buf, false));
        }
    }
    Err(frame_still_over_cap_error())
}

/// Centre-crop decoded frames square, shrink to at most [`FRAME_DIM`], run the
/// see-through-centre gate and walk [`FRAME_LADDER`] until the encode fits
/// [`MAX_FRAME_ANIMATED_BYTES`].
fn encode_frame_animation(
    frames: &[(image::RgbaImage, i32)],
) -> Result<(Vec<u8>, bool), String> {
    let (w, h) = (frames[0].0.width(), frames[0].0.height());
    if w == 0 || h == 0 {
        return Err("Animation has zero dimensions".into());
    }
    let (x, y, cw, ch) = frame_crop_rect(w, h);

    let mut prepared: Vec<(image::RgbaImage, i32)> = Vec::new();
    let mut prepared_dims = (0u32, 0u32);
    let mut last_rung = (0u32, 0f32);
    // Every rung is tried: how much a lower quality saves depends on the art (fine
    // noise lost three quarters from 80 to 50, coarse noise a fifth), so no
    // size over the cap proves a later rung of the same side cannot fit.
    for &(per_mille, quality) in &FRAME_LADDER {
        let side = frame_rung_side(cw, per_mille);
        // The floor folds small sources' rungs onto one side.
        if (side, quality) == last_rung {
            continue;
        }
        last_rung = (side, quality);
        let (dw, dh) = (side, side);
        if prepared_dims != (dw, dh) {
            prepared = crop_resize_frames(frames, (x, y, cw, ch), dw, dh);
            prepared_dims = (dw, dh);
            // Averaged over frames: a bird crossing the middle for three
            // frames of thirty is fine, a permanent blob is not.
            let opacity_sum: f32 = prepared.iter().map(|(f, _)| frame_centre_opacity(f)).sum();
            if opacity_sum / prepared.len() as f32 > FRAME_HOLE_MAX_OPAQUE {
                return Err(frame_hole_error());
            }
        }
        let webp = encode_animation_frames(&prepared, (dw, dh), quality)?;
        if webp.len() <= MAX_FRAME_ANIMATED_BYTES {
            return Ok((webp, true));
        }
    }
    Err(frame_anim_over_cap_error())
}

