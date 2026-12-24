//! Camera raw files (docs/plan.md §5; owner, 2026-12-24), through paranoid-raw: our owner's own
//! reader, no `unsafe`, its work metered.
//!
//! What the sensor saw is not developed. A camera puts a JPEG of its own in beside it, mostly as
//! large as the photograph: that is shown, decoded as any JPEG is (`cartouche-format-jpeg`), and
//! marked [`Extent::Preview`](cartouche_format::Extent::Preview) so that the title says so.
//! Always the largest: the small ones are often of another shape.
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
use cartouche_format_tiff::Tiff;

#[derive(Debug)]
pub struct Raw;

/// The work allowed to tell a raw file from others, about a millisecond. A file's directories take
/// a hundredth of it; the search of a whole file for its picture is left to `probe`.
const TELLING_WORK: u64 = 1 << 20;

/// Our limits, in paranoid-raw's terms, work included.
fn their_limits(limits: Limits) -> paranoid_raw::Limits {
    paranoid_raw::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_raw::Error) -> FormatError {
    match e {
        paranoid_raw::Error::NotRaw => FormatError::Corrupt("not a camera raw file"),
        paranoid_raw::Error::NoPreview => {
            FormatError::Unsupported("a camera raw file with no preview in it")
        }
        paranoid_raw::Error::Preview(what) => FormatError::Corrupt(what),
        paranoid_raw::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_raw::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_raw::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The limits when only telling what a file is.
fn telling_limits() -> paranoid_raw::Limits {
    paranoid_raw::Limits { max_work: TELLING_WORK, ..Default::default() }
}

/// Whether `head` begins as a raw file does. Many are TIFF by their form, and say in their
/// directories that they are raw: this is asked before TIFF is. One that has no preview, or whose
/// preview is not found at once, is raw all the same.
fn looks_like_raw(head: &[u8]) -> bool {
    !matches!(paranoid_raw::probe(head, telling_limits()), Err(paranoid_raw::Error::NotRaw))
}

/// What is shown of a raw file: the format it is in, its bytes, and what it is.
type Shown<'d> = (&'static dyn Format, &'d [u8], ImageInfo);

/// The largest preview that is a JPEG we show, turned as the raw file says. In a file without one,
/// the picture a TIFF reader finds, if any: some old DNGs have a small one that is not JPEG.
fn preview(data: &[u8], limits: Limits) -> Result<Shown<'_>, FormatError> {
    let found = match paranoid_raw::probe(data, their_limits(limits)) {
        Err(none @ paranoid_raw::Error::NoPreview) => {
            let info = Tiff.probe(data, limits).map_err(|_not_shown| error(none))?;
            return Ok((&Tiff, data, info));
        }
        found => found.map_err(error)?,
    };
    let orientation =
        Orientation::from_exif(u16::from(found.orientation)).unwrap_or(Orientation::Identity);
    let mut why = None;
    for one in &found.previews {
        let jpeg = one.jpeg(data);
        match Jpeg.probe(jpeg, limits) {
            Ok(info) => return Ok((&Jpeg, jpeg, ImageInfo { orientation, ..info })),
            Err(e) => why = why.or(Some(e)),
        }
    }
    Err(why.unwrap_or(error(paranoid_raw::Error::NoPreview)))
}

impl Format for Raw {
    fn name(&self) -> &'static str {
        "raw"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &[
            "image/x-adobe-dng",
            "image/x-canon-cr2",
            "image/x-canon-cr3",
            "image/x-canon-crw",
            "image/x-fuji-raf",
            "image/x-nikon-nef",
            "image/x-nikon-nrw",
            "image/x-olympus-orf",
            "image/x-panasonic-rw2",
            "image/x-pentax-pef",
            "image/x-samsung-srw",
            "image/x-sony-arw",
            "image/x-sony-sr2",
        ]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_raw)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        preview(data, limits).map(|(_, _, info)| info)
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        let (format, own, now) = preview(data, limits)?;
        if now.stored != info.stored {
            return Err(FormatError::Corrupt("the raw file changed between probe and decode"));
        }
        format.decode(own, &now, hint, limits).map(Raster::preview)
    }
}

#[cfg(test)]
mod tests {
    use super::{Raw, looks_like_raw, telling_limits};
    use cartouche_format::{Extent, Format, FormatError, Limits, Orientation};

    const RAF: &[u8] = include_bytes!("../../formats/tests/fixtures/raw/fuji.raf");
    const DNG: &[u8] = include_bytes!("../../formats/tests/fixtures/raw/turned.dng");
    const TIFF: &[u8] = include_bytes!("../../formats/tests/fixtures/tiff/rgb-raw.tif");

    #[test]
    fn a_tiff_is_raw_only_when_it_says_so() {
        assert!(looks_like_raw(RAF) && looks_like_raw(DNG));
        assert!(!looks_like_raw(TIFF));
        assert!(!looks_like_raw(b"\x89PNG\r\n\x1a\n") && !looks_like_raw(b""));
        // Larger than is searched only to tell what it is.
        let mut long = RAF[..100].to_vec();
        long.resize(3 << 20, 0);
        let told = paranoid_raw::probe(&long, telling_limits());
        assert_eq!(told.err(), Some(paranoid_raw::Error::WorkLimit));
        assert!(looks_like_raw(&long));
    }

    #[test]
    fn the_picture_is_marked_as_a_preview_and_one_cut_short_as_damaged() {
        let shown = |data: &[u8]| {
            let info = Raw.probe(data, Limits::default()).unwrap();
            Raw.decode(data, &info, info.stored, Limits::default()).unwrap().extent
        };
        assert_eq!(shown(RAF), Extent::Preview);
        assert_eq!(shown(&RAF[..RAF.len() * 3 / 4]), Extent::Damaged);
        let info = Raw.probe(DNG, Limits::default()).unwrap();
        assert_eq!(Some(info.orientation), Orientation::from_exif(6), "as the raw file says");
    }

    #[test]
    fn a_dng_whose_picture_is_no_jpeg_is_shown_through_tiff() {
        let plain = include_bytes!("../../formats/tests/fixtures/raw/plain.dng");
        assert!(looks_like_raw(plain));
        let info = Raw.probe(plain, Limits::default()).unwrap();
        let shown = Raw.decode(plain, &info, info.stored, Limits::default()).unwrap();
        assert_eq!((shown.size.width(), shown.extent), (64, Extent::Preview));
    }

    #[test]
    fn a_raw_file_without_a_preview_says_so() {
        assert_eq!(
            Raw.probe(&RAF[..200], Limits::default()),
            Err(FormatError::Unsupported("a camera raw file with no preview in it"))
        );
    }
}
