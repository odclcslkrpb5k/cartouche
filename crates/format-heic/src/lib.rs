//! HEIC, as phones make it (docs/plan.md §5, §11; owner, 2026-12-25), through paranoid-heic and
//! paranoid-hevc: our owner's own decoders, no `unsafe`, their work metered, a grid's frames on up to four
//! threads.
//!
//! HEVC is under patents in many countries. So the registry has this format only with its `heic` feature,
//! which is off by default: without it no HEVC is built into the viewer.
//!
//! The decoder has already cut, turned and mirrored the picture as the file says, so nothing is
//! left for an orientation. Colours come as sRGB, those brighter than white toned down, unless the
//! file has an ICC profile: then as stored, for the profile. Pictures that move are not played.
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
    names_brand, threads,
};
use paranoid_heic::Way;

#[derive(Debug)]
pub struct Heic;

/// Our limits, in paranoid-heic's terms. Twice the work, as its own default: a phone's photo of 200 MP takes 1.4 times what
/// others may (14 s on four threads, 2026-12-25), and the helper's deadline holds as for all.
fn their_limits(limits: Limits) -> paranoid_heic::Limits {
    paranoid_heic::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work.saturating_mul(2),
    }
}

fn error(e: paranoid_heic::Error) -> FormatError {
    match e {
        paranoid_heic::Error::Truncated => FormatError::Truncated,
        paranoid_heic::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_heic::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_heic::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_heic::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_heic::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The brands of files with HEVC pictures (ISO/IEC 23008-12, annex B): stills, and then those that move, which
/// may have a still too.
const BRANDS: &[[u8; 4]] =
    &[*b"heic", *b"heix", *b"heim", *b"heis", *b"hevc", *b"hevx", *b"hevm", *b"hevs"];

/// The box of an HEVC picture's settings.
const SETTINGS: &[u8] = b"hvcC";
/// Where they are looked for: as much of a file as is read to list a folder.
const HEAD: usize = 4096;

/// By its brands; or it is of some still, it does not say which (`mif1` alone, as libheif names one of pictures
/// laid over each other), and has the settings of an HEVC picture.
fn looks_like_heic(head: &[u8]) -> bool {
    names_brand(head, BRANDS)
        || names_brand(head, &[*b"mif1"])
            && !names_brand(head, &[*b"avif"])
            && head.get(..HEAD).unwrap_or(head).windows(SETTINGS.len()).any(|own| own == SETTINGS)
}

/// A copy of the file's profile, whose size is the file's to say.
fn copied(profile: &[u8]) -> Result<Vec<u8>, FormatError> {
    let mut own = Vec::new();
    own.try_reserve_exact(profile.len())
        .map_err(|_e| FormatError::TooLarge { width: 0, height: 0 })?;
    own.extend_from_slice(profile);
    Ok(own)
}

impl Format for Heic {
    fn name(&self) -> &'static str {
        "heic"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/heic", "image/heif"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_heic)
    }

    fn peak_bytes_a_pixel(&self, _animated: bool) -> u8 {
        // Its samples are held in 16 bits; most with transparency and colours for each pixel: 18, and 20 for
        // two such pictures laid over each other.
        20
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_heic::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized HEIC"))?;
        limits.check(stored)?;
        let icc = paranoid_heic::profile(data, their_limits(limits)).map_err(error)?;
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
        let image = paranoid_heic::decode_metered_threads(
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
            return Err(FormatError::Corrupt("the HEIC changed between probe and decode"));
        }
        // A sound file may have something left out: what is not known here.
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
    use super::{Heic, looks_like_heic};
    use cartouche_format::{
        Extent, Format, FormatError, ImageInfo, Limits, Raster, Size, TOO_MUCH_WORK,
    };

    const PLAIN: &[u8] = include_bytes!("../../formats/tests/fixtures/heic/photo-420.heic");
    const GRID: &[u8] = include_bytes!("../../formats/tests/fixtures/heic/grid.heic");

    fn shown(data: &[u8]) -> Raster {
        let info = Heic.probe(data, Limits::default()).unwrap();
        Heic.decode(data, &info, info.stored, Limits::default()).unwrap()
    }

    #[test]
    fn only_a_file_that_names_a_brand_of_hevc_pictures_is_one() {
        assert!(looks_like_heic(b"\0\0\0\x18ftypheic\0\0\0\0mif1heicrest"), "a phone's");
        assert!(looks_like_heic(b"\0\0\0\x18ftypmif1\0\0\0\0mif1heixrest"), "compatible with it");
        assert!(looks_like_heic(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevcrest"), "one that moves");
        assert!(!looks_like_heic(b"\0\0\0\x18ftypavif\0\0\0\0mif1miafrest"));
        assert!(
            !looks_like_heic(b"\0\0\0\x14ftypmif1\0\0\0\0mif1rest"),
            "of what, it does not say"
        );
        assert!(looks_like_heic(b"\0\0\0\x14ftypmif1\0\0\0\0mif1..hvcC"), "its settings do");
        assert!(!looks_like_heic(b"\0\0\0\x18ftypavif\0\0\0\0mif1avif..hvcC"), "another's");
        assert!(!looks_like_heic(b"\0\0\0\x14ftypisom\0\0\0\0isom..hvcC"), "a film");
        assert!(!looks_like_heic(b"\0\0\0\x18ftypcrx \0\0\0\x01crx isomrest"));
        assert!(!looks_like_heic(b""));
    }

    #[test]
    fn settings_are_looked_for_where_a_folder_is_read_and_no_further() {
        let with = |before: usize| {
            let mut head = b"\0\0\0\x14ftypmif1\0\0\0\0mif1".to_vec();
            head.resize(before, 0);
            head.extend_from_slice(b"hvcC");
            looks_like_heic(&head)
        };
        assert!(with(4092) && !with(4093));
    }

    #[test]
    fn the_profile_in_the_file_is_given_whole() {
        let file = include_bytes!("../../formats/tests/fixtures/heic/profile.heic");
        let icc = Heic.probe(file, Limits::default()).unwrap().icc.unwrap();
        assert_eq!(icc.get(36..40), Some(&b"acsp"[..]), "a profile's own mark");
        let says = icc.first_chunk::<4>().map(|&size| u32::from_be_bytes(size));
        assert_eq!(says, u32::try_from(icc.len()).ok(), "as long as it says it is");
        assert_eq!(Heic.probe(PLAIN, Limits::default()).unwrap().icc, None);
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        assert_eq!((shown(PLAIN).extent, shown(GRID).extent), (Extent::Whole, Extent::Whole));
        let part = shown(&GRID[..GRID.len() * 3 / 4]);
        assert_eq!((part.size, part.extent), (shown(GRID).size, Extent::Damaged));
        assert_ne!(part.pixels, shown(GRID).pixels);
    }

    #[test]
    fn pictures_laid_over_each_other_are_shown_whole() {
        let layers = shown(include_bytes!("../../formats/tests/fixtures/heic/layers.heic"));
        assert_eq!((layers.size, layers.extent), (Size::new(90, 60).unwrap(), Extent::Whole));
    }

    #[test]
    fn a_picture_with_something_not_known_about_it_says_so() {
        // Its settings, which the file says have to be known, by a name that is not.
        let mut file = PLAIN.to_vec();
        let at = file.windows(4).position(|name| name == b"pixi").unwrap();
        file[at..at + 4].copy_from_slice(b"none");
        // (That it has to be known is the first bit where the property is given to the picture.)
        let owners = file.windows(4).position(|name| name == b"ipma").unwrap();
        for v in &mut file[owners + 15..owners + 15 + usize::from(PLAIN[owners + 14])] {
            *v |= 0x80;
        }
        let part = shown(&file);
        assert_eq!(part.extent, Extent::LeftOut);
        assert_eq!(part.pixels, shown(PLAIN).pixels);
    }

    #[test]
    fn a_picture_may_take_twice_the_work_of_others_and_no_more() {
        let mut spent = 0;
        let theirs = super::their_limits(Limits::default());
        paranoid_heic::decode_metered(PLAIN, super::Way::default(), theirs, &mut spent).unwrap();
        let info = Heic.probe(PLAIN, Limits::default()).unwrap();
        let within = |max_work| {
            let limits = Limits { max_work, ..Limits::default() };
            Heic.decode(PLAIN, &info, info.stored, limits).err()
        };
        assert_eq!(within(spent.div_ceil(2)), None);
        assert_eq!(within(spent.div_ceil(2) - 1), Some(TOO_MUCH_WORK));
    }

    #[test]
    fn a_picture_of_another_size_than_was_probed_is_refused() {
        let info = Heic.probe(PLAIN, Limits::default()).unwrap();
        let other = ImageInfo { stored: Size::new(64, 47).unwrap(), ..info };
        assert_eq!(
            Heic.decode(PLAIN, &other, other.stored, Limits::default()).err(),
            Some(FormatError::Corrupt("the HEIC changed between probe and decode"))
        );
    }
}
