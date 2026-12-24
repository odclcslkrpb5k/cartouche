//! AVIF (docs/plan.md §5; owner, 2026-12-24), through paranoid-avif and paranoid-av1: our owner's
//! own decoders, no `unsafe`, their work metered, on up to four threads.
//!
//! The decoder has already cut, turned and mirrored the picture as the file says, so nothing is
//! left for an orientation. Colours come as sRGB, those brighter than white toned down, unless the
//! file has an ICC profile: then as stored, for the profile. An animation is shown as the still
//! picture that is in it. Of a layered picture only the first layer is shown, marked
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
use paranoid_avif::Way;

#[derive(Debug)]
pub struct Avif;

/// Our limits, in paranoid-avif's terms, work included.
fn their_limits(limits: Limits) -> paranoid_avif::Limits {
    paranoid_avif::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_avif::Error) -> FormatError {
    match e {
        paranoid_avif::Error::Truncated => FormatError::Truncated,
        paranoid_avif::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_avif::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_avif::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_avif::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_avif::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// Whether `head` begins with a file type box that names AVIF, as its own kind or among those it
/// is compatible with. HEIC, Canon's CR3 and films begin with such a box too.
fn looks_like_avif(head: &[u8]) -> bool {
    let Some((size, rest)) = head.split_first_chunk::<4>() else { return false };
    let Some(brands) = rest.strip_prefix(b"ftyp") else { return false };
    let inside = usize::try_from(u32::from_be_bytes(*size)).unwrap_or(0).saturating_sub(8);
    let brands = brands.get(..inside).unwrap_or(brands);
    let is_avif = |brand: &[u8; 4]| matches!(brand, b"avif" | b"avis");
    // Its own kind, that one's version, which is no brand, and those it is compatible with.
    match brands.as_chunks::<4>().0 {
        [own, _version, others @ ..] => is_avif(own) || others.iter().any(is_avif),
        [own] => is_avif(own),
        [] => false,
    }
}

/// A copy of the file's profile, whose size is the file's to say.
fn copied(profile: &[u8]) -> Result<Vec<u8>, FormatError> {
    let mut own = Vec::new();
    own.try_reserve_exact(profile.len())
        .map_err(|_e| FormatError::TooLarge { width: 0, height: 0 })?;
    own.extend_from_slice(profile);
    Ok(own)
}

impl Format for Avif {
    fn name(&self) -> &'static str {
        "avif"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/avif"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_avif)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_avif::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized AVIF"))?;
        limits.check(stored)?;
        let icc = paranoid_avif::profile(data, their_limits(limits)).map_err(error)?;
        Ok(ImageInfo {
            stored,
            orientation: Orientation::Identity,
            icc: icc.map(copied).transpose()?,
        })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let image = paranoid_avif::decode_metered_threads(
            data,
            Way::default(),
            their_limits(limits),
            &mut 0,
            threads(),
        )
        .map_err(error)?;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the AVIF changed between probe and decode"));
        }
        // A sound file may have something left out: a sharper layer, or what is not known here.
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
    use super::{Avif, looks_like_avif};
    use cartouche_format::{Extent, Format, Limits, Raster};

    const PLAIN: &[u8] = include_bytes!("../../formats/tests/fixtures/avif/photo-420.avif");
    const LAYERED: &[u8] = include_bytes!("../../formats/tests/fixtures/avif/layered.avif");

    fn shown(data: &[u8]) -> Raster {
        let info = Avif.probe(data, Limits::default()).unwrap();
        Avif.decode(data, &info, info.stored, Limits::default()).unwrap()
    }

    #[test]
    fn only_a_file_that_names_avif_among_its_brands_is_one() {
        assert!(looks_like_avif(b"\0\0\0\x14ftypavif\0\0\0\0mif1rest"));
        assert!(looks_like_avif(b"\0\0\0\x18ftypmif1\0\0\0\0miafavifrest"), "compatible with it");
        assert!(looks_like_avif(b"\0\0\0\x14ftypavis\0\0\0\0avisrest"), "an animation");
        assert!(!looks_like_avif(b"\0\0\0\x18ftypheic\0\0\0\0mif1heicrest"));
        assert!(!looks_like_avif(b"\0\0\0\x18ftypcrx \0\0\0\x01crx isomrest"));
        assert!(!looks_like_avif(b"\0\0\0\x14ftypheicavifmif1rest"), "a version is no brand");
        assert!(!looks_like_avif(b"\0\0\0\x14ftypheic\0\0\0\0mif1avif"), "past the box");
        assert!(!looks_like_avif(b"") && !looks_like_avif(b"\0\0\0\x14ftyp"));
    }

    #[test]
    fn a_layered_picture_shown_by_its_first_layer_says_so() {
        assert_eq!(shown(PLAIN).extent, Extent::Whole);
        assert_eq!(shown(LAYERED).extent, Extent::LeftOut);
    }

    #[test]
    fn the_profile_in_the_file_is_given_whole() {
        let file = include_bytes!("../../formats/tests/fixtures/avif/profile.avif");
        let icc = Avif.probe(file, Limits::default()).unwrap().icc.unwrap();
        assert_eq!(icc.get(36..40), Some(&b"acsp"[..]), "a profile's own mark");
        let says = icc.first_chunk::<4>().map(|&size| u32::from_be_bytes(size));
        assert_eq!(says, u32::try_from(icc.len()).ok(), "as long as it says it is");
        assert_eq!(Avif.probe(PLAIN, Limits::default()).unwrap().icc, None);
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        assert_eq!(shown(&PLAIN[..PLAIN.len() * 3 / 4]).extent, Extent::Damaged);
    }
}
