//! XCF (docs/plan.md §5; owner, 2026-12-24), GIMP's own files, through paranoid-xcf: our owner's
//! own decoder, no `unsafe`, its work metered, on up to four threads.
//!
//! Such a file has no picture of all its layers together, so they are put together as GIMP does it.
//! A layer with an effect of GIMP 3 on it is shown without it, and the raster is then marked
//! [`Extent::LeftOut`](cartouche_format::Extent::LeftOut) so that the title says so.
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

#[derive(Debug)]
pub struct Xcf;

/// Our limits, in paranoid-xcf's terms, work included.
fn their_limits(limits: Limits) -> paranoid_xcf::Limits {
    paranoid_xcf::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_xcf::Error) -> FormatError {
    match e {
        paranoid_xcf::Error::Truncated => FormatError::Truncated,
        paranoid_xcf::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_xcf::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_xcf::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_xcf::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_xcf::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

impl Format for Xcf {
    fn name(&self) -> &'static str {
        "xcf"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/x-xcf"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"gimp xcf ")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_xcf::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized XCF"))?;
        limits.check(stored)?;
        // The profile is of the picture as we get it: for a file of linear light, the decoder has
        // put sRGB's curve in it, which the samples have (plan §11, 2026-12-25).
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc: info.icc })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let image =
            paranoid_xcf::decode_metered_threads(data, their_limits(limits), &mut 0, threads())
                .map_err(error)?;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the XCF changed between probe and decode"));
        }
        // A sound file may have something left out: an effect, or more than the work allowed.
        if image.missing.damaged {
            raster.cut_short()
        } else if image.missing.is_nothing() {
            Ok(raster)
        } else {
            Ok(raster.left_out())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Xcf;
    use cartouche_format::{Extent, Format, Limits, Raster};

    const LAYERS: &[u8] = include_bytes!("../../formats/tests/fixtures/xcf/layers.xcf");
    const EFFECT: &[u8] = include_bytes!("../../formats/tests/fixtures/xcf/effect.xcf");

    fn shown(data: &[u8], limits: Limits) -> Raster {
        let info = Xcf.probe(data, limits).unwrap();
        Xcf.decode(data, &info, info.stored, limits).unwrap()
    }

    #[test]
    fn an_effect_not_drawn_is_left_out_and_not_damage() {
        assert_eq!(shown(LAYERS, Limits::default()).extent, Extent::Whole);
        assert_eq!(shown(EFFECT, Limits::default()).extent, Extent::LeftOut);
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        let part = &LAYERS[..LAYERS.len() * 3 / 4];
        assert_eq!(shown(part, Limits::default()).extent, Extent::Damaged);
    }
}
