//! PSD and PSB (docs/plan.md §5; owner, 2026-12-24), Photoshop's files, through paranoid-psd: our
//! owner's own decoder, no `unsafe`, its work metered.
//!
//! Shown is the picture of all layers together that Photoshop puts in a file for others to show;
//! the layers are not read. A file saved without it has a thumbnail at most, a JPEG: that is shown
//! then, marked [`Extent::Preview`](cartouche_format::Extent::Preview) so that the title says so.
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
use cartouche_format_jpeg::Jpeg;
use paranoid_psd::Mode;

#[derive(Debug)]
pub struct Psd;

/// Our limits, in paranoid-psd's terms, work included.
fn their_limits(limits: Limits) -> paranoid_psd::Limits {
    paranoid_psd::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_psd::Error) -> FormatError {
    match e {
        paranoid_psd::Error::Truncated => FormatError::Truncated,
        paranoid_psd::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_psd::Error::NoPicture => {
            FormatError::Unsupported("a Photoshop file saved without a picture for other programs")
        }
        paranoid_psd::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_psd::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_psd::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_psd::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The profile, when it is of the pixels we get. Those of inks and Lab come as sRGB, and so do
/// those of 32 bits, which are light. (One of greys is for the colour step to use or not, as with
/// the other formats.)
fn profile(mode: Mode, depth: u8, icc: Option<Vec<u8>>) -> Option<Vec<u8>> {
    let kept = match mode {
        Mode::Rgb | Mode::Indexed | Mode::Grey => depth <= 16,
        Mode::Bitmap | Mode::Cmyk | Mode::Multichannel | Mode::Duotone | Mode::Lab => false,
    };
    icc.filter(|_profile| kept)
}

/// Whether the pixels we get are near the picture's colours and not right: inks without their
/// profile, or grey in place of the inks it is to be printed in.
fn approximate(mode: Mode) -> bool {
    match mode {
        Mode::Cmyk | Mode::Multichannel | Mode::Duotone => true,
        Mode::Bitmap | Mode::Grey | Mode::Indexed | Mode::Rgb | Mode::Lab => false,
    }
}

impl Format for Psd {
    fn name(&self) -> &'static str {
        "psd"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/vnd.adobe.photoshop"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"8BPS")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_psd::probe(data, their_limits(limits)).map_err(error)?;
        if !info.picture {
            let small = paranoid_psd::thumbnail(data).ok_or(paranoid_psd::Error::NoPicture);
            return Jpeg.probe(small.map_err(error)?, limits);
        }
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized PSD"))?;
        limits.check(stored)?;
        let icc = profile(info.mode, info.depth, info.icc);
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let image = match paranoid_psd::decode(data, their_limits(limits)) {
            Err(none @ paranoid_psd::Error::NoPicture) => {
                let small = paranoid_psd::thumbnail(data).ok_or_else(|| error(none))?;
                return Jpeg.decode(small, info, hint, limits).map(Raster::preview);
            }
            image => image.map_err(error)?,
        };
        let mode = paranoid_psd::probe(data, their_limits(limits)).map_err(error)?.mode;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the PSD changed between probe and decode"));
        }
        let raster = if approximate(mode) { raster.with_approximate_colours() } else { raster };
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
mod tests {
    use super::{Psd, profile};
    use cartouche_format::{Extent, Format, FormatError, Limits, Raster};
    use paranoid_psd::Mode;

    const RGB: &[u8] = include_bytes!("../../formats/tests/fixtures/psd/rgb.psd");
    const INKS: &[u8] = include_bytes!("../../formats/tests/fixtures/psd/inks.psd");
    const SMALL: &[u8] = include_bytes!("../../formats/tests/fixtures/psd/thumbnail-only.psd");

    fn shown(data: &[u8]) -> Result<Raster, FormatError> {
        let info = Psd.probe(data, Limits::default())?;
        Psd.decode(data, &info, info.stored, Limits::default())
    }

    #[test]
    fn a_file_without_its_picture_shows_the_thumbnail_and_says_so() {
        let small = shown(SMALL).unwrap();
        assert_eq!((small.size.width(), small.extent), (64, Extent::Preview));
        // Its thumbnail's resource (1036) made one of no meaning: nothing to show, and why.
        let mut none = SMALL.to_vec();
        let at = none.windows(6).position(|w| w == b"8BIM\x04\x0c").unwrap();
        none[at + 4] = 0x0f;
        assert!(matches!(shown(&none), Err(FormatError::Unsupported(_))));
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        assert_eq!(shown(RGB).unwrap().extent, Extent::Whole);
        assert!(!shown(RGB).unwrap().approximate && shown(INKS).unwrap().approximate);
        assert_eq!(shown(&RGB[..RGB.len() - 700]).unwrap().extent, Extent::Damaged);
    }

    #[test]
    fn a_profile_is_kept_only_where_it_is_of_our_pixels() {
        let kept = |mode, depth| profile(mode, depth, Some(vec![1])).is_some();
        assert!(kept(Mode::Rgb, 8) && kept(Mode::Rgb, 16) && kept(Mode::Indexed, 8));
        assert!(kept(Mode::Grey, 8));
        assert!(!kept(Mode::Rgb, 32), "light, turned to sRGB");
        assert!(!kept(Mode::Cmyk, 8) && !kept(Mode::Lab, 8) && !kept(Mode::Duotone, 8));
    }
}
