//! PNG and APNG (docs/plan.md §5), through paranoid-png: our owner's own decoder (plan §11,
//! 2026-12-21), no `unsafe`, its samples equal to libpng's, its work metered. `decode` gives
//! the image a viewer without APNG support shows; `animation` composes the APNG frames (M6).
//!
//! Image data that ends early, fails its CRC or holds a bad filter type is shown as far as it
//! decoded, the rest black (transparent in an image with alpha), and marked incomplete. In an
//! animation that holds for the first frame; a later one that is damaged ends the playback.
//! Reads outside data, so it carries the no-panic lint block (docs/plan.md §7).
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
    Animation, Channels, Format, FormatError, Frame, ImageInfo, Limits, Magic, Meter, Orientation,
    Passes, Raster, Size, TOO_MUCH_WORK, clamp_delay,
};
use std::sync::Arc;

#[derive(Debug)]
pub struct Png;

/// Our limits, in paranoid-png's terms, work included (for `Frames`, its allowance covers one
/// pass).
fn their_limits(limits: Limits) -> paranoid_png::Limits {
    paranoid_png::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

/// Our limits, with only what is left of `meter`'s allowance to spend.
fn lent(limits: Limits, meter: &Meter) -> paranoid_png::Limits {
    paranoid_png::Limits { max_work: meter.left(), ..their_limits(limits) }
}

fn error(e: paranoid_png::Error) -> FormatError {
    match e {
        paranoid_png::Error::Truncated => FormatError::Truncated,
        paranoid_png::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_png::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_png::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_png::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_png::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// An animation frame after the first, decoded in full, or refused: playback ends before it.
fn whole(image: paranoid_png::Image) -> Result<paranoid_png::Raster, FormatError> {
    if image.complete { Ok(image.raster) } else { Err(FormatError::Truncated) }
}

/// The raster's size in our terms.
fn size_of(raster: &paranoid_png::Raster) -> Result<Size, FormatError> {
    let s = raster.size();
    Size::new(s.width(), s.height()).ok_or(FormatError::Corrupt("zero-sized PNG"))
}

/// The decoded samples as RGB or RGBA: grey is widened, RGB and RGBA are kept as they are.
fn ours(raster: paranoid_png::Raster) -> Result<Raster, FormatError> {
    let size = size_of(&raster)?;
    let count = raster.channels().count();
    let samples = raster.into_samples();
    let (channels, pixels) = match count {
        3 => (Channels::Rgb, samples),
        4 => (Channels::Rgba, samples),
        1 => (Channels::Rgb, samples.iter().flat_map(|&l| [l, l, l]).collect()),
        2 => (
            Channels::Rgba,
            samples.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect(),
        ),
        _ => return Err(FormatError::Unsupported("a PNG sample layout")),
    };
    Raster::new(size, channels, pixels)
}

/// A frame's samples as RGBA.
fn rgba(raster: paranoid_png::Raster) -> Result<Vec<u8>, FormatError> {
    let count = raster.channels().count();
    let samples = raster.into_samples();
    Ok(match count {
        4 => samples,
        3 => samples.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
        1 => samples.iter().flat_map(|&l| [l, l, l, 255]).collect(),
        2 => samples.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect(),
        _ => return Err(FormatError::Unsupported("a PNG sample layout")),
    })
}

/// Decodes `data`, its work charged to `meter`: paranoid-png is lent what is left of the
/// allowance and charges its work before it does it, so a decode that would pass the limit
/// fails before it starts (BD-10). For ICO's PNG entries too.
///
/// # Errors
/// Why the PNG cannot be shown; [`TOO_MUCH_WORK`] past the meter's limit.
pub fn decode_metered(
    data: &[u8],
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let mut spent = 0;
    let decoded = paranoid_png::decode_metered(data, lent(limits, meter), &mut spent);
    meter.charge(spent)?;
    let image = decoded.map_err(error)?;
    let raster = ours(image.raster)?;
    if image.complete { Ok(raster) } else { raster.cut_short() }
}

impl Format for Png {
    fn name(&self) -> &'static str {
        "png"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/png", "image/apng"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"\x89PNG\r\n\x1a\n")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_png::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized PNG"))?;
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
        let raster = decode_metered(data, limits, &mut Meter::new(limits))?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the PNG changed between probe and decode"));
        }
        Ok(raster)
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        let found = paranoid_png::probe(&data, their_limits(limits)).map_err(error)?;
        match found.animation {
            // One frame, or none, is a still image; so is an APNG whose frame controls are
            // invalid (paranoid-png gives no animation then), as browsers show it.
            Some(a) if a.frames > 1 => {
                Ok(Some(Box::new(ApngAnimation::new(data, info.stored, limits)?)))
            }
            Some(_) | None => Ok(None),
        }
    }
}

/// `src` over `dst`, straight (not premultiplied) alpha, rounded.
fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = u32::from(dst[3]);
    // Alpha scaled by 255: sa·255 + da·(255 − sa).
    let keep = da.saturating_mul(255u32.saturating_sub(sa));
    let alpha = sa.saturating_mul(255).saturating_add(keep);
    let channel = |s: u8, d: u8| {
        let num = u32::from(s)
            .saturating_mul(sa)
            .saturating_mul(255)
            .saturating_add(u32::from(d).saturating_mul(keep))
            .saturating_add(alpha / 2);
        u8::try_from(num.checked_div(alpha).unwrap_or(0)).unwrap_or(u8::MAX)
    };
    let a = u8::try_from(alpha.saturating_add(127) / 255).unwrap_or(u8::MAX);
    [channel(src[0], dst[0]), channel(src[1], dst[1]), channel(src[2], dst[2]), a]
}

/// A frame's rectangle on the canvas.
#[derive(Clone, Copy)]
struct Rect {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

/// An APNG played: each frame blended onto the canvas, then disposed of as it asks.
struct ApngAnimation {
    data: Arc<[u8]>,
    limits: Limits,
    canvas: Size,
    /// The frames of this pass; its work allowance covers the pass.
    frames: paranoid_png::Frames<Arc<[u8]>>,
    /// The first frame of the pass is still to come.
    first: bool,
    /// The canvas, RGBA, transparent black at the start of each pass (APNG).
    image: Vec<u8>,
    /// The canvas before a frame that will be undone (dispose "previous").
    saved: Option<Vec<u8>>,
    /// The last frame shown and what to do with it before the next.
    after: Option<(Rect, paranoid_png::Dispose)>,
    passes: Passes,
}

impl ApngAnimation {
    fn new(data: Arc<[u8]>, canvas: Size, limits: Limits) -> Result<Self, FormatError> {
        let too_large = FormatError::TooLarge { width: canvas.width(), height: canvas.height() };
        let len = usize::try_from(canvas.pixels())
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or(too_large)?;
        let frames =
            paranoid_png::Frames::new(Arc::clone(&data), their_limits(limits)).map_err(error)?;
        let passes = match frames.info().animation.map(|a| a.plays) {
            Some(0) => Passes::Forever,
            Some(n) => Passes::Times(n),
            None => Passes::Times(1),
        };
        Ok(Self {
            data,
            limits,
            canvas,
            frames,
            first: true,
            image: vec![0; len],
            saved: None,
            after: None,
            passes,
        })
    }

    /// Byte ranges of each row of `rect` that lies on the canvas, clipped.
    fn rows(&self, rect: Rect) -> Vec<std::ops::Range<usize>> {
        let cw = usize::try_from(self.canvas.width()).unwrap_or(0);
        let ch = usize::try_from(self.canvas.height()).unwrap_or(0);
        let right = rect.left.saturating_add(rect.width).min(cw);
        let bottom = rect.top.saturating_add(rect.height).min(ch);
        (rect.top.min(bottom)..bottom)
            .map(|y| {
                let row = y.saturating_mul(cw);
                let from = row.saturating_add(rect.left.min(right)).saturating_mul(4);
                from..row.saturating_add(right).saturating_mul(4)
            })
            .collect()
    }
}

impl Animation for ApngAnimation {
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
        // The previous frame's disposal, now that it has been shown.
        match self.after.take() {
            Some((rect, paranoid_png::Dispose::Background)) => {
                for range in self.rows(rect) {
                    if let Some(row) = self.image.get_mut(range) {
                        row.fill(0);
                    }
                }
            }
            Some((_, paranoid_png::Dispose::Previous)) => {
                if let Some(saved) = self.saved.take() {
                    self.image = saved;
                }
            }
            Some((_, paranoid_png::Dispose::None)) | None => {}
        }
        let Some(frame) = self.frames.next_frame().map_err(error)? else {
            return Ok(None);
        };
        let to = |v: u32| usize::try_from(v).unwrap_or(usize::MAX);
        // The first frame is shown as far as it goes, as a still is.
        let first = std::mem::replace(&mut self.first, false);
        let complete = frame.image.complete;
        let pixels = if first { frame.image.raster } else { whole(frame.image)? };
        let size = pixels.size();
        let rect = Rect {
            left: to(frame.x),
            top: to(frame.y),
            width: to(size.width()),
            height: to(size.height()),
        };
        // APNG reads "previous" on the first frame as "background". Here the two are the same:
        // the canvas before the first frame is transparent black, which is what either leaves.
        let dispose = frame.dispose;
        if dispose == paranoid_png::Dispose::Previous {
            self.saved = Some(self.image.clone());
        }
        let pixels = rgba(pixels)?;
        let row_bytes = rect.width.saturating_mul(4).max(1);
        for (src, range) in pixels.chunks_exact(row_bytes).zip(self.rows(rect)) {
            let Some(dst) = self.image.get_mut(range) else { continue };
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = match frame.blend {
                    paranoid_png::Blend::Source => *s,
                    paranoid_png::Blend::Over => over(*s, *d),
                };
            }
        }
        self.after = Some((rect, dispose));
        // delay_num / delay_den seconds; a denominator of 0 means 100 (APNG).
        let den = if frame.delay_den == 0 { 100 } else { u32::from(frame.delay_den) };
        let ms = u32::from(frame.delay_num).saturating_mul(1000).checked_div(den).unwrap_or(0);
        let raster = Raster::new(self.canvas, Channels::Rgba, self.image.clone())?;
        let raster = if complete { raster } else { raster.cut_short()? };
        Ok(Some(Frame { raster, delay_ms: clamp_delay(ms) }))
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        self.frames = paranoid_png::Frames::new(Arc::clone(&self.data), their_limits(self.limits))
            .map_err(error)?;
        self.first = true;
        self.image.fill(0);
        self.saved = None;
        self.after = None;
        Ok(())
    }

    fn passes(&self) -> Passes {
        self.passes
    }
}

#[cfg(test)]
mod tests {
    use super::Png;
    use cartouche_format::{Extent, Format, FormatError, Limits, Meter, TOO_MUCH_WORK};

    /// An 8-bit RGB PNG from the conformance fixtures.
    const RGB8: &[u8] = include_bytes!("../../formats/tests/fixtures/png/rgb8.png");

    #[test]
    fn over_composes_straight_alpha_as_apng_says() {
        // The spec in floating point: a = sa + da(1 − sa); c = (cs·sa + cd·da(1 − sa)) / a.
        let spec = |s: [u8; 4], d: [u8; 4]| -> [f64; 4] {
            let (sa, da) = (f64::from(s[3]) / 255.0, f64::from(d[3]) / 255.0);
            let a = sa + da * (1.0 - sa);
            let c = |k: usize| (f64::from(s[k]) * sa + f64::from(d[k]) * da * (1.0 - sa)) / a;
            [c(0), c(1), c(2), a * 255.0]
        };
        for (s, d) in [
            ([255, 0, 0, 128], [48, 54, 0, 207]),
            ([0, 0, 255, 160], [10, 200, 30, 255]),
            ([255, 255, 255, 1], [0, 0, 0, 1]),
            ([12, 34, 56, 254], [200, 100, 50, 30]),
        ] {
            let got = super::over(s, d);
            for (k, want) in spec(s, d).into_iter().enumerate() {
                assert!((f64::from(got[k]) - want).abs() <= 1.0, "{s:?} over {d:?}: {got:?}");
            }
        }
        assert_eq!(super::over([1, 2, 3, 255], [9, 9, 9, 9]), [1, 2, 3, 255], "opaque replaces");
        assert_eq!(super::over([1, 2, 3, 0], [9, 9, 9, 9]), [9, 9, 9, 9], "clear leaves");
    }

    #[test]
    fn our_limits_reach_the_decoder() {
        let ours = Limits { max_side: 100, max_pixels: 5000, max_bytes: 0, max_work: 12_345 };
        let theirs = super::their_limits(ours);
        assert_eq!((theirs.max_side, theirs.max_pixels), (100, 5000));
        assert_eq!(theirs.max_work, 12_345);
    }

    #[test]
    fn magic_is_the_png_signature() {
        assert!(Png.magic().matches(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!Png.magic().matches(b"\xff\xd8\xff"));
    }

    #[test]
    fn a_bare_signature_is_truncated_and_garbage_is_corrupt() {
        assert_eq!(Png.probe(b"\x89PNG\r\n\x1a\n", Limits::default()), Err(FormatError::Truncated));
        assert!(matches!(
            // A whole first chunk (13 bytes and a CRC) that is not IHDR.
            Png.probe(b"\x89PNG\r\n\x1a\n\0\0\0\x0dXXXXjunkjunkjunk!crc!", Limits::default()),
            Err(FormatError::Corrupt(_))
        ));
    }

    #[test]
    fn a_png_cut_short_is_shown_as_far_as_it_goes() {
        let whole = RGB8;
        let info = Png.probe(whole, Limits::default()).unwrap();
        let all = Png.decode(whole, &info, info.stored, Limits::default()).unwrap();
        assert_eq!(all.extent, Extent::Whole);
        // The last image data and IEND gone: paranoid-png decodes what is there, as incomplete.
        let cut = whole.get(..whole.len() - 40).unwrap();
        let part = Png.decode(cut, &info, info.stored, Limits::default()).unwrap();
        assert_eq!(part.extent, Extent::Damaged);
        assert_eq!(part.pixels[..64 * 3], all.pixels[..64 * 3], "the first row is there");
        assert_ne!(part.pixels, all.pixels);
    }

    #[test]
    fn image_data_with_no_zlib_header_is_refused() {
        // Raw deflate where a zlib stream belongs: libpng refuses it, and so do we (it decoded
        // as whole before paranoid-codecs 6422739).
        let raw = b"\x89PNG\x0d\x0a\x1a\x0a\x00\x00\x00\x0dIHDR\x00\x00\x00\x04\x00\x00\x00\x01\
            \x08\x00\x00\x00\x00\xdcWP\x11\x00\x00\x00\x07IDATc`ece\x07\x00\x82\xe0\xbd\
            \xda\x00\x00\x00\x00IEND\xaeB`\x82";
        let info = Png.probe(raw, Limits::default()).unwrap();
        assert!(Png.decode(raw, &info, info.stored, Limits::default()).is_err());
    }

    #[test]
    fn its_work_reaches_our_meter_exactly_and_is_charged_before_it_is_done() {
        let mut theirs = 0;
        let limits = Limits::default();
        paranoid_png::decode_metered(RGB8, super::their_limits(limits), &mut theirs).unwrap();
        assert!(theirs > 0);
        let mut meter = Meter::new(limits);
        meter.charge(7).unwrap();
        super::decode_metered(RGB8, limits, &mut meter).unwrap();
        assert_eq!(meter.spent(), theirs + 7, "all of it, added to what was spent before");
        let short = Limits { max_work: theirs + 6, ..limits };
        let mut meter = Meter::new(short);
        meter.charge(7).unwrap();
        assert_eq!(super::decode_metered(RGB8, short, &mut meter), Err(TOO_MUCH_WORK));
    }

    #[test]
    fn a_meters_allowance_is_lent_and_the_rest_of_our_limits_kept() {
        let limits = Limits { max_side: 100, max_pixels: 5000, max_bytes: 0, max_work: 50 };
        let mut meter = Meter::new(limits);
        meter.charge(20).unwrap();
        let lent = super::lent(limits, &meter);
        assert_eq!((lent.max_side, lent.max_pixels, lent.max_work), (100, 5000, 30));
    }

    #[test]
    fn every_sample_layout_becomes_rgba_for_a_frame() {
        let size = paranoid_png::Size::new(1, 1).unwrap();
        let frame = |count, alpha, samples: &[u8]| {
            let channels = paranoid_png::Channels::new(count, alpha).unwrap();
            super::rgba(paranoid_png::Raster::new(size, channels, samples.to_vec()).unwrap())
        };
        assert_eq!(frame(1, false, &[7]), Ok(vec![7, 7, 7, 255]));
        assert_eq!(frame(2, true, &[7, 9]), Ok(vec![7, 7, 7, 9]));
        assert_eq!(frame(3, false, &[1, 2, 3]), Ok(vec![1, 2, 3, 255]));
        assert_eq!(frame(4, true, &[1, 2, 3, 4]), Ok(vec![1, 2, 3, 4]));
    }
}
