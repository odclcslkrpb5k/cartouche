//! JPEG (docs/plan.md §4.3, §5), through paranoid-jpeg (owner, 2026-12-20; §11): no `unsafe`,
//! output equal to libjpeg-turbo's sample for sample, and its work metered. Decoded at the
//! smallest DCT scale of 1/8, 1/4, 1/2 or 1/1 that covers the target, on up to four threads:
//! measured 2026-12-20, opening at 1/2 within 1-23 ms of jpeg-decoder's SIMD build, progressive
//! files faster.
//!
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
    Format, FormatError, ImageInfo, Limits, Magic, Orientation, Raster, Size, TOO_MUCH_WORK,
    threads,
};
use paranoid_jpeg::{ColorSpace, Scale, Transform};

#[derive(Debug)]
pub struct Jpeg;

/// The smallest DCT scale at which both sides cover `hint`, or the full size where the hint asks
/// for more.
fn scale_for(stored: Size, hint: Size) -> Scale {
    let (w, h) = (stored.width(), stored.height());
    Scale::covering((w, h), hint.width().min(w), hint.height().min(h))
}

fn error(e: paranoid_jpeg::Error, stored: Option<Size>) -> FormatError {
    match e {
        paranoid_jpeg::Error::Truncated => FormatError::Truncated,
        paranoid_jpeg::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_jpeg::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_jpeg::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        // Its work is capped (about 17 s) below the helper's deadline: a file built to make a
        // decoder spin, such as thousands of tiny progressive scans.
        paranoid_jpeg::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_jpeg::Error::OutOfMemory => match stored {
            Some(s) => FormatError::TooLarge { width: s.width(), height: s.height() },
            None => FormatError::Corrupt("a JPEG too large to decode"),
        },
    }
}

fn their_limits(limits: Limits) -> paranoid_jpeg::Limits {
    paranoid_jpeg::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

/// The headers.
fn header(data: &[u8], limits: Limits) -> Result<(paranoid_jpeg::Info, Size), FormatError> {
    let info = paranoid_jpeg::probe(data, their_limits(limits)).map_err(|e| error(e, None))?;
    let stored =
        Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized JPEG"))?;
    limits.check(stored)?;
    Ok((info, stored))
}

impl Format for Jpeg {
    fn name(&self) -> &'static str {
        "jpeg"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/jpeg"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"\xff\xd8\xff")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let (info, stored) = header(data, limits)?;
        let orientation = info
            .exif
            .as_deref()
            .and_then(cartouche_metadata::exif_orientation)
            .or_else(|| info.xmp.as_deref().and_then(cartouche_metadata::xmp_orientation))
            .unwrap_or(Orientation::Identity);
        // A profile of inks is not one of the pixels we get.
        let inks = matches!(info.color_space(), ColorSpace::Cmyk | ColorSpace::Ycck);
        let icc = info.icc.filter(|_profile| !inks);
        Ok(ImageInfo { stored, orientation, icc })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let (_, stored) = header(data, limits)?;
        let image = paranoid_jpeg::decode_metered_threads(
            data,
            scale_for(stored, hint),
            Transform::Auto,
            // Inks are stored inverted, whether or not a marker says so: every program does it.
            true,
            their_limits(limits),
            &mut 0,
            threads(),
        )
        .map_err(|e| error(e, Some(stored)))?;
        let complete = image.complete;
        let out = image.raster.size();
        let size = Size::new(out.width(), out.height())
            .ok_or(FormatError::Corrupt("zero-sized JPEG output"))?;
        let count = image.raster.channels().count();
        let raster = match count {
            4 => Raster::from_inks(size, image.raster.samples())?,
            1 | 3 => {
                Raster::from_samples(out.width(), out.height(), count, image.raster.into_samples())?
            }
            _ => return Err(FormatError::Unsupported("a JPEG of this colour space")),
        };
        // A damaged file: the part that decoded, the rest mid-grey, as libjpeg leaves it.
        if complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
mod tests {
    use super::Jpeg;
    use cartouche_format::{Format, FormatError, Limits};

    #[test]
    fn the_scale_covers_both_axes_of_the_hint() {
        use super::scale_for;
        use cartouche_format::Size;
        use paranoid_jpeg::Scale;
        let s = |w, h| Size::new(w, h).unwrap();
        // Either-axis would pick 1/8 (height 1 meets 1), giving width 500 (M2 review).
        assert_eq!(scale_for(s(4000, 3), s(1916, 1)), Scale::Half);
        // A ±1 px case: 801x800 at a 201x201 hint needs 1/2 (401x400), not 1/4 (201x200, one row
        // short).
        assert_eq!(scale_for(s(801, 800), s(201, 201)), Scale::Half);
        assert_eq!(scale_for(s(4000, 3000), s(1344, 1008)), Scale::Half);
        assert_eq!(scale_for(s(4000, 3000), s(4000, 3000)), Scale::Full);
        // A hint past the image asks for no more than the image.
        assert_eq!(scale_for(s(64, 48), s(9000, 9000)), Scale::Full);
        assert_eq!(scale_for(s(64, 48), s(1, 1)), Scale::Eighth);
        assert_eq!(scale_for(s(1600, 1200), s(400, 300)), Scale::Quarter);
    }

    #[test]
    fn our_limits_reach_the_decoder() {
        let ours = Limits { max_side: 100, max_pixels: 5000, max_bytes: 0, max_work: 12_345 };
        let theirs = super::their_limits(ours);
        assert_eq!((theirs.max_side, theirs.max_pixels), (100, 5000));
        assert_eq!(theirs.max_work, 12_345);
    }

    #[test]
    fn magic_is_soi_then_a_marker() {
        assert!(Jpeg.magic().matches(b"\xff\xd8\xff\xe0"));
        assert!(!Jpeg.magic().matches(b"\xff\xd8\x00"));
    }

    #[test]
    fn a_bare_soi_is_truncated_and_garbage_is_refused() {
        assert_eq!(Jpeg.probe(b"\xff\xd8", Limits::default()), Err(FormatError::Truncated));
        assert!(Jpeg.probe(b"\xff\xd8\xff\xc0junk", Limits::default()).is_err());
    }

    #[test]
    fn inks_are_shown_with_approximate_colours_and_without_their_profile() {
        let shown = |data: &[u8]| {
            let info = Jpeg.probe(data, Limits::default()).unwrap();
            let raster = Jpeg.decode(data, &info, info.stored, Limits::default()).unwrap();
            (raster.approximate, info.icc.is_some())
        };
        let inks = include_bytes!("../../formats/tests/fixtures/jpeg/cmyk.jpg");
        assert!(
            paranoid_jpeg::probe(inks, super::their_limits(Limits::default()))
                .unwrap()
                .icc
                .is_some()
        );
        assert_eq!(shown(inks), (true, false));
        assert_eq!(
            shown(include_bytes!("../../formats/tests/fixtures/jpeg/ycck.jpg")),
            (true, false)
        );
        let plain = include_bytes!("../../formats/tests/fixtures/jpeg/baseline-420.jpg");
        assert_eq!(shown(plain), (false, false));
    }
}
