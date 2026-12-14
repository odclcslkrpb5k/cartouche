//! WebP (docs/plan.md §5): lossy, lossless and extended, through the `image-webp` crate
//! (`forbid(unsafe_code)`). An animation's first frame is shown until M6 animates.
//!
//! EXIF orientation and the ICC profile come from the extended format's chunks. Reads outside
//! data, so it carries the no-panic lint block (docs/plan.md §7).
#![deny(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::string_slice,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

use cartouche_format::{
    Animation, Channels, Format, FormatError, Frame, ImageInfo, Limits, Magic, Orientation, Passes,
    Raster, Size, clamp_delay,
};
use image_webp::{DecodingError, WebPDecoder};
use std::io::Cursor;
use std::sync::Arc;

#[derive(Debug)]
pub struct Webp;

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a non-exhaustive upstream enum of ~30 variants: truncation and limits are told \
              apart, every other one is a corrupt file"
)]
fn error(e: &DecodingError) -> FormatError {
    match e {
        DecodingError::IoError(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            FormatError::Truncated
        }
        DecodingError::ImageTooLarge | DecodingError::MemoryLimitExceeded => {
            FormatError::TooLarge { width: 0, height: 0 }
        }
        _ => FormatError::Corrupt("not a valid WebP"),
    }
}

/// A decoder whose own allocations are capped by `limits` (as RGBA of the largest image).
fn decoder<R: std::io::BufRead + std::io::Seek>(
    input: R,
    limits: Limits,
) -> Result<WebPDecoder<R>, FormatError> {
    let mut d = WebPDecoder::new(input).map_err(|e| error(&e))?;
    d.set_memory_limit(usize::try_from(limits.max_pixels.saturating_mul(4)).unwrap_or(usize::MAX));
    Ok(d)
}

/// `RIFF....WEBP`: the container, then the format's own tag.
fn looks_like_webp(head: &[u8]) -> bool {
    head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice())
}

impl Format for Webp {
    fn name(&self) -> &'static str {
        "webp"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/webp"]
    }

    fn magic(&self) -> Magic {
        // RIFF alone is shared (WAV, AVI): the WEBP tag at offset 8 decides.
        Magic::Content(looks_like_webp)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let mut d = decoder(Cursor::new(data), limits)?;
        let (w, h) = d.dimensions();
        let stored = Size::new(w, h).ok_or(FormatError::Corrupt("zero-sized WebP"))?;
        limits.check(stored)?;
        // Metadata that cannot be read is metadata absent, not a failed image.
        let orientation = d
            .exif_metadata()
            .ok()
            .flatten()
            .as_deref()
            .and_then(cartouche_metadata::exif_orientation)
            .unwrap_or(Orientation::Identity);
        let icc = d.icc_profile().ok().flatten();
        Ok(ImageInfo { stored, orientation, icc })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let mut d = decoder(Cursor::new(data), limits)?;
        let (w, h) = d.dimensions();
        let size = Size::new(w, h).ok_or(FormatError::Corrupt("zero-sized WebP"))?;
        if size != info.stored {
            return Err(FormatError::Corrupt("the WebP changed between probe and decode"));
        }
        let len = d.output_buffer_size().ok_or(FormatError::TooLarge { width: w, height: h })?;
        let mut buf = vec![0u8; len];
        d.read_image(&mut buf).map_err(|e| error(&e))?;
        let channels = if d.has_alpha() { Channels::Rgba } else { Channels::Rgb };
        Raster::new(size, channels, buf)
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        let d = decoder(Cursor::new(Arc::clone(&data)), limits)?;
        // `read_frame` panics on a still image: only an animation with frames to play gets here.
        if !d.is_animated() || d.num_frames() < 2 {
            return Ok(None);
        }
        Ok(Some(Box::new(WebpAnimation::new(data, info.stored, limits)?)))
    }
}

/// An animated WebP played: `image-webp` composes each frame on its canvas (blend and dispose
/// included) and gives its duration.
struct WebpAnimation {
    data: Arc<[u8]>,
    limits: Limits,
    canvas: Size,
    decoder: WebPDecoder<Cursor<Arc<[u8]>>>,
    buf: Vec<u8>,
    channels: Channels,
    passes: Passes,
}

impl WebpAnimation {
    fn new(data: Arc<[u8]>, canvas: Size, limits: Limits) -> Result<Self, FormatError> {
        let decoder = decoder(Cursor::new(Arc::clone(&data)), limits)?;
        let too_large = FormatError::TooLarge { width: canvas.width(), height: canvas.height() };
        let buf = vec![0; decoder.output_buffer_size().ok_or(too_large)?];
        let channels = if decoder.has_alpha() { Channels::Rgba } else { Channels::Rgb };
        // WebP's loop count is passes in all; 0 plays forever.
        let passes = match decoder.loop_count() {
            image_webp::LoopCount::Forever => Passes::Forever,
            image_webp::LoopCount::Times(n) => Passes::Times(u32::from(n.get())),
        };
        Ok(Self { data, limits, canvas, decoder, buf, channels, passes })
    }
}

impl Animation for WebpAnimation {
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
        match self.decoder.read_frame(&mut self.buf) {
            Ok(ms) => {
                let raster = Raster::new(self.canvas, self.channels, self.buf.clone())?;
                Ok(Some(Frame { raster, delay_ms: clamp_delay(ms) }))
            }
            Err(DecodingError::NoMoreFrames) => Ok(None),
            Err(e) => Err(error(&e)),
        }
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        *self = Self::new(Arc::clone(&self.data), self.canvas, self.limits)?;
        Ok(())
    }

    fn passes(&self) -> Passes {
        self.passes
    }
}

#[cfg(test)]
mod tests {
    use super::Webp;
    use cartouche_format::{Format, Limits};

    #[test]
    fn magic_needs_the_webp_tag_not_just_riff() {
        assert!(Webp.magic().matches(b"RIFF\x10\0\0\0WEBPVP8 "));
        assert!(!Webp.magic().matches(b"RIFF\x10\0\0\0WAVEfmt "));
        assert!(Webp.probe(b"RIFF\x04\0\0\0WEBP", Limits::default()).is_err());
    }
}
