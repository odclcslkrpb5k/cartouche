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
    Channels, Format, FormatError, ImageInfo, Limits, Magic, Orientation, Raster, Size,
    TOO_MUCH_WORK,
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

/// `samples` of `count` channels as RGB or RGBA. Ink (255 is full cover) becomes the light it
/// leaves, with no profile: (255 - ink) x (255 - black) / 255.
fn to_rgb(
    colour: Colour,
    count: usize,
    samples: Vec<u8>,
) -> Result<(Channels, Vec<u8>), FormatError> {
    Ok(match (colour, count) {
        (Colour::Rgb, 3) => (Channels::Rgb, samples),
        (Colour::Rgb, 4) => (Channels::Rgba, samples),
        (Colour::Grey, 1) => (Channels::Rgb, samples.iter().flat_map(|&l| [l, l, l]).collect()),
        (Colour::Grey, 2) => (
            Channels::Rgba,
            samples.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect(),
        ),
        (Colour::Cmyk, 4) => (
            Channels::Rgb,
            samples
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[c, m, y, k]| {
                    let light = |ink: u8| {
                        let v = u32::from(!ink).saturating_mul(u32::from(!k)) / 255;
                        u8::try_from(v).unwrap_or(u8::MAX)
                    };
                    [light(c), light(m), light(y)]
                })
                .collect(),
        ),
        (Colour::Grey | Colour::Rgb | Colour::Cmyk, _) => {
            return Err(FormatError::Unsupported("a TIFF sample layout"));
        }
    })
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
        let image = paranoid_tiff::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        if (size.width(), size.height()) != (info.stored.width(), info.stored.height()) {
            return Err(FormatError::Corrupt("the TIFF changed between probe and decode"));
        }
        let count = image.raster.channels().count();
        let (channels, pixels) = to_rgb(image.colour, count, image.raster.into_samples())?;
        let raster = Raster::new(info.stored, channels, pixels)?;
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
mod tests {
    use super::{Colour, Tiff, to_rgb};
    use cartouche_format::{Channels, Format, FormatError, Limits};

    #[test]
    fn every_sample_layout_becomes_rgb_or_rgba() {
        let of = |colour, count, px: &[u8]| to_rgb(colour, count, px.to_vec());
        assert_eq!(of(Colour::Grey, 1, &[7, 9]), Ok((Channels::Rgb, vec![7, 7, 7, 9, 9, 9])));
        assert_eq!(of(Colour::Grey, 2, &[7, 9]), Ok((Channels::Rgba, vec![7, 7, 7, 9])));
        assert_eq!(of(Colour::Rgb, 3, &[1, 2, 3]), Ok((Channels::Rgb, vec![1, 2, 3])));
        assert_eq!(of(Colour::Rgb, 4, &[1, 2, 3, 4]), Ok((Channels::Rgba, vec![1, 2, 3, 4])));
        // No ink is white, full black is black whatever the rest, and half of each multiplies.
        let ink = [0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 55, 0, 55, 55, 55, 155];
        let light = [255, 255, 255, 0, 0, 0, 0, 255, 200, 78, 78, 78];
        assert_eq!(of(Colour::Cmyk, 4, &ink), Ok((Channels::Rgb, light.to_vec())));
        assert!(of(Colour::Cmyk, 5, &[0; 5]).is_err());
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
}
