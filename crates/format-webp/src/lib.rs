//! WebP (docs/plan.md §5): lossy, lossless and extended, still and animated, through
//! paranoid-webp, our owner's own decoder (plan §11): no `unsafe`, libwebp's pixels, work metered.
//!
//! It gives each frame of an animation as stored; blending and disposal are here, as libwebp's
//! own animation decoder does them. Reads outside data, so it carries the no-panic lint block
//! (docs/plan.md §7).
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
    Raster, Size, TOO_MUCH_WORK, clamp_delay,
};
use std::sync::Arc;

#[derive(Debug)]
pub struct Webp;

/// Our limits, in paranoid-webp's terms, work included (for `Frames`, it covers one pass).
fn their_limits(limits: Limits) -> paranoid_webp::Limits {
    paranoid_webp::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_webp::Error) -> FormatError {
    match e {
        paranoid_webp::Error::Truncated => FormatError::Truncated,
        paranoid_webp::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_webp::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_webp::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_webp::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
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
        let info = paranoid_webp::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized WebP"))?;
        limits.check(stored)?;
        let orientation = info
            .exif
            .as_deref()
            .and_then(cartouche_metadata::exif_orientation)
            .unwrap_or(Orientation::Identity);
        Ok(ImageInfo { stored, orientation, icc: info.icc })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let image = paranoid_webp::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        if (size.width(), size.height()) != (info.stored.width(), info.stored.height()) {
            return Err(FormatError::Corrupt("the WebP changed between probe and decode"));
        }
        let channels =
            if image.raster.channels().count() == 4 { Channels::Rgba } else { Channels::Rgb };
        let raster = Raster::new(info.stored, channels, image.raster.into_samples())?;
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        let found = paranoid_webp::probe(&data, their_limits(limits)).map_err(error)?;
        match found.animation {
            Some(a) if a.frames > 1 => {
                // WebP's loop count is passes in all; 0 plays forever.
                let passes = match a.plays {
                    0 => Passes::Forever,
                    n => Passes::Times(u32::from(n)),
                };
                Ok(Some(Box::new(WebpAnimation::new(data, info.stored, passes, limits)?)))
            }
            Some(_) | None => Ok(None),
        }
    }
}

/// `src` over `dst`, straight alpha, in libwebp's own arithmetic (`BlendPixelNonPremult` in its
/// `anim_decode.c`), but for a pixel put over nothing: libwebp rounds its colour down by 1.
fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    // As they are, not through arithmetic that rounds down.
    if sa == 255 || dst[3] == 0 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let kept = u32::from(dst[3]).saturating_mul(256u32.saturating_sub(sa)) >> 8;
    let alpha = sa.saturating_add(kept);
    let scale = (1u32 << 24).checked_div(alpha).unwrap_or(0);
    let channel = |s: u8, d: u8| {
        let sum = u32::from(s).saturating_mul(sa).saturating_add(u32::from(d).saturating_mul(kept));
        u8::try_from(sum.saturating_mul(scale) >> 24).unwrap_or(u8::MAX)
    };
    [
        channel(src[0], dst[0]),
        channel(src[1], dst[1]),
        channel(src[2], dst[2]),
        u8::try_from(alpha).unwrap_or(u8::MAX),
    ]
}

/// A frame's rectangle on the canvas.
#[derive(Clone, Copy)]
struct Rect {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

/// An animated WebP played: each frame blended onto the canvas, then disposed of as it asks.
struct WebpAnimation {
    data: Arc<[u8]>,
    limits: Limits,
    canvas: Size,
    /// The frames of this pass; its work allowance covers the pass.
    frames: paranoid_webp::Frames<Arc<[u8]>>,
    /// The first frame of the pass is still to come.
    first: bool,
    /// The canvas, RGBA, transparent black at the start of each pass. The file's background colour
    /// is not used, as in browsers and libwebp's decoder.
    image: Vec<u8>,
    /// What to clear before the next frame.
    clear: Option<Rect>,
    passes: Passes,
}

impl WebpAnimation {
    fn new(
        data: Arc<[u8]>,
        canvas: Size,
        passes: Passes,
        limits: Limits,
    ) -> Result<Self, FormatError> {
        let too_large = FormatError::TooLarge { width: canvas.width(), height: canvas.height() };
        let len = usize::try_from(canvas.pixels())
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or(too_large)?;
        let frames =
            paranoid_webp::Frames::new(Arc::clone(&data), their_limits(limits)).map_err(error)?;
        let image = vec![0; len];
        Ok(Self { data, limits, canvas, frames, first: true, image, clear: None, passes })
    }

    /// The part of each row of `rect` that lies on the canvas.
    fn rows(&mut self, rect: Rect) -> impl Iterator<Item = &mut [[u8; 4]]> {
        let width = usize::try_from(self.canvas.width()).unwrap_or(1).max(1);
        let right = rect.left.saturating_add(rect.width).min(width);
        self.image
            .as_chunks_mut::<4>()
            .0
            .chunks_exact_mut(width)
            .skip(rect.top)
            .take(rect.height)
            .map(move |row| row.get_mut(rect.left..right).unwrap_or_default())
    }
}

impl Animation for WebpAnimation {
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
        // The previous frame's disposal, now that it has been shown.
        if let Some(rect) = self.clear.take() {
            self.rows(rect).for_each(|row| row.fill([0; 4]));
        }
        let Some(frame) = self.frames.next_frame().map_err(error)? else {
            return Ok(None);
        };
        // The first frame is shown as far as it goes, as a still is; a later one in part ends the
        // animation before it.
        let first = std::mem::replace(&mut self.first, false);
        let complete = frame.image.complete;
        if !first && !complete {
            return Err(FormatError::Truncated);
        }
        let to = |v: u32| usize::try_from(v).unwrap_or(usize::MAX);
        let size = frame.image.raster.size();
        let rect = Rect {
            left: to(frame.x),
            top: to(frame.y),
            width: to(size.width()),
            height: to(size.height()),
        };
        let own = frame.image.raster.samples().as_chunks::<4>().0;
        for (own, row) in own.chunks_exact(rect.width.max(1)).zip(self.rows(rect)) {
            for (d, s) in row.iter_mut().zip(own) {
                *d = match frame.blend {
                    paranoid_webp::Blend::Source => *s,
                    paranoid_webp::Blend::Over => over(*s, *d),
                };
            }
        }
        self.clear = (frame.dispose == paranoid_webp::Dispose::Background).then_some(rect);
        let raster = Raster::new(self.canvas, Channels::Rgba, self.image.clone())?;
        let raster = if complete { raster } else { raster.cut_short()? };
        Ok(Some(Frame { raster, delay_ms: clamp_delay(frame.duration) }))
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        self.frames = paranoid_webp::Frames::new(Arc::clone(&self.data), their_limits(self.limits))
            .map_err(error)?;
        self.first = true;
        self.image.fill(0);
        self.clear = None;
        Ok(())
    }

    fn passes(&self) -> Passes {
        self.passes
    }
}

#[cfg(test)]
mod tests {
    use super::{Webp, over};
    use cartouche_format::{Extent, Format, FormatError, Limits, Raster};

    #[test]
    fn an_opaque_pixel_and_one_over_nothing_are_copied_exactly() {
        // Through the arithmetic both would lose 1: 199, not 200.
        assert_eq!(over([200, 100, 50, 255], [10, 20, 30, 128]), [200, 100, 50, 255]);
        assert_eq!(over([200, 100, 50, 100], [10, 20, 30, 0]), [200, 100, 50, 100]);
        assert_eq!(over([200, 100, 50, 0], [10, 20, 30, 128]), [10, 20, 30, 128]);
    }

    /// The frames of an animation until it ends, or why it stopped.
    fn play(data: &[u8]) -> (Vec<Raster>, Option<FormatError>) {
        let mut frames = Vec::new();
        let Ok(info) = Webp.probe(data, Limits::default()) else { return (frames, None) };
        let Ok(Some(mut anim)) = Webp.animation(data.into(), &info, Limits::default()) else {
            return (frames, None);
        };
        loop {
            match anim.next_frame() {
                Ok(Some(frame)) => frames.push(frame.raster),
                Ok(None) => return (frames, None),
                Err(e) => return (frames, Some(e)),
            }
        }
    }

    #[test]
    fn a_damaged_first_frame_is_shown_and_a_later_one_ends_the_animation() {
        let data = include_bytes!("../../formats/tests/fixtures/anim/compose.webp");
        let (whole, _) = play(data);
        assert_eq!(whole.len(), 6);
        // Cut anywhere: whole frames, then why it stopped.
        let mut stopped_later = 0;
        for len in (0..data.len()).step_by(16) {
            let (frames, stopped) = play(&data[..len]);
            // (Cut in its first frame it has no other, and is a still.)
            for (i, (frame, all)) in frames.iter().zip(&whole).enumerate() {
                assert_eq!(frame.extent, Extent::Whole, "cut at {len}: frame {i}");
                assert_eq!(frame.pixels, all.pixels, "cut at {len}: frame {i}");
            }
            stopped_later += usize::from(frames.len() > 1 && stopped.is_some());
        }
        assert!(stopped_later > 0);
        // Damaged inside its first frame, which is shown as far as it goes.
        let from = data.windows(4).position(|w| w == b"ANMF").unwrap() + 40;
        let first_in_part = (from..from + 80).step_by(4).any(|at| {
            let mut data = data.to_vec();
            data[at..at + 4].fill(0xff);
            play(&data).0.first().is_some_and(|frame| frame.extent == Extent::Damaged)
        });
        assert!(first_in_part);
    }

    #[test]
    fn magic_needs_the_webp_tag_not_just_riff() {
        assert!(Webp.magic().matches(b"RIFF\x10\0\0\0WEBPVP8 "));
        assert!(!Webp.magic().matches(b"RIFF\x10\0\0\0WAVEfmt "));
        assert!(Webp.probe(b"RIFF\x04\0\0\0WEBP", Limits::default()).is_err());
    }
}
