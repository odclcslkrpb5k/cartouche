//! TIFF (docs/plan.md §5), through paranoid-tiff: our owner's own decoder (plan §11, 2026-12-22), no
//! `unsafe`, its samples equal to libtiff's, its work metered. It chooses the full-resolution page,
//! turns palettes and `YCbCr` into RGB, divides associated alpha out and rounds 16 bits to 8.
//!
//! Here, only what Cartouche's raster asks: grey widened to RGB, and CMYK converted naively (no
//! profile). A damaged strip or tile costs only itself: the rest is shown and marked incomplete.
//! Refused, by name: old-style JPEG, CIE Lab, signed and floating-point samples.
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
};
use paranoid_tiff::Colour;

#[derive(Debug)]
pub struct Tiff;

/// Our limits, in paranoid-tiff's terms, work included.
fn their_limits(limits: Limits) -> paranoid_tiff::Limits {
    paranoid_tiff::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_tiff::Error) -> FormatError {
    match e {
        paranoid_tiff::Error::Truncated => FormatError::Truncated,
        paranoid_tiff::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_tiff::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_tiff::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_tiff::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_tiff::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// `samples` of `count` channels as RGB or RGBA: grey widened, inks as the light they leave.
fn raster(
    colour: Colour,
    size: Size,
    count: usize,
    samples: Vec<u8>,
) -> Result<Raster, FormatError> {
    match (colour, count) {
        (Colour::Cmyk, 4) => Raster::from_inks(size, &samples),
        (Colour::Rgb, 3 | 4) | (Colour::Grey, 1 | 2) => {
            Raster::from_samples(size.width(), size.height(), count, samples)
        }
        (Colour::Grey | Colour::Rgb | Colour::Cmyk, _) => {
            Err(FormatError::Unsupported("a TIFF sample layout"))
        }
    }
}

impl Format for Tiff {
    fn name(&self) -> &'static str {
        "tiff"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/tiff"]
    }

    fn magic(&self) -> Magic {
        // Little-endian ("II*\0") or big-endian ("MM\0*"); BigTIFF uses 43 instead of 42.
        Magic::Content(|head| {
            matches!(head.get(..4), Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+"))
        })
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_tiff::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized TIFF"))?;
        limits.check(stored)?;
        let orientation =
            Orientation::from_exif(u16::from(info.orientation)).unwrap_or(Orientation::Identity);
        // A profile of inks is not one of the pixels we get.
        let icc = info.icc.filter(|_profile| info.colour != Colour::Cmyk);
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
        let image = paranoid_tiff::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        if (size.width(), size.height()) != (info.stored.width(), info.stored.height()) {
            return Err(FormatError::Corrupt("the TIFF changed between probe and decode"));
        }
        let count = image.raster.channels().count();
        let raster = raster(image.colour, info.stored, count, image.raster.into_samples())?;
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
mod tests {
    use super::{Colour, Tiff};
    use cartouche_format::{Channels, Format, FormatError, Limits, Size};

    #[test]
    fn every_sample_layout_becomes_rgb_or_rgba() {
        let of = |colour, count, width, px: &[u8]| {
            super::raster(colour, Size::new(width, 1).unwrap(), count, px.to_vec())
                .map(|r| (r.channels, r.pixels, r.approximate))
        };
        let (rgb, rgba) = (Channels::Rgb, Channels::Rgba);
        assert_eq!(of(Colour::Grey, 1, 2, &[7, 9]), Ok((rgb, vec![7, 7, 7, 9, 9, 9], false)));
        assert_eq!(of(Colour::Grey, 2, 1, &[7, 9]), Ok((rgba, vec![7, 7, 7, 9], false)));
        assert_eq!(of(Colour::Rgb, 3, 1, &[1, 2, 3]), Ok((rgb, vec![1, 2, 3], false)));
        assert_eq!(of(Colour::Rgb, 4, 1, &[1, 2, 3, 4]), Ok((rgba, vec![1, 2, 3, 4], false)));
        // Inks: near, and not right, so marked.
        assert_eq!(of(Colour::Cmyk, 4, 1, &[55, 0, 55, 155]), Ok((rgb, vec![78, 100, 78], true)));
        assert!(of(Colour::Cmyk, 5, 1, &[0; 5]).is_err());
    }

    #[test]
    fn our_limits_reach_the_decoder() {
        let ours = Limits { max_side: 100, max_pixels: 5000, max_bytes: 0, max_work: 12_345 };
        let theirs = super::their_limits(ours);
        assert_eq!((theirs.max_side, theirs.max_pixels), (100, 5000));
        assert_eq!(theirs.max_work, 12_345);
    }

    #[test]
    fn a_header_alone_is_truncated_and_garbage_is_refused() {
        assert_eq!(Tiff.probe(b"II*\0\x08\0\0\0", Limits::default()), Err(FormatError::Truncated));
        assert!(Tiff.probe(b"II*\0junkjunkjunk", Limits::default()).is_err());
    }

    #[test]
    fn a_profile_of_inks_is_not_kept() {
        let inks = include_bytes!("../../formats/tests/fixtures/tiff/cmyk.tif");
        let limits = Limits::default();
        assert!(paranoid_tiff::probe(inks, super::their_limits(limits)).unwrap().icc.is_some());
        assert_eq!(Tiff.probe(inks, limits).unwrap().icc, None);
    }
}
