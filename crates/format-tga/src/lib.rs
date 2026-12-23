//! TGA (docs/plan.md §5): Truevision TGA 2.0, through paranoid-tga: our owner's own decoder (plan
//! §11, 2026-12-23), no `unsafe`, its work metered. A file cut short is shown as far as it goes.
//!
//! TGA has no signature, so it is accepted only when the file's extension says so and its header
//! is one a TGA has ([`Magic::Extension`]).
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

#[derive(Debug)]
pub struct Tga;

/// Whether `head` begins as a TGA does; how large it says it is does not matter here.
fn valid_header(head: &[u8]) -> bool {
    let limits = paranoid_tga::Limits { max_side: u32::MAX, max_pixels: u64::MAX, max_work: 0 };
    paranoid_tga::probe(head, limits).is_ok()
}

/// Our limits, in paranoid-tga's terms, work included.
fn their_limits(limits: Limits) -> paranoid_tga::Limits {
    paranoid_tga::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_tga::Error) -> FormatError {
    match e {
        paranoid_tga::Error::Truncated => FormatError::Truncated,
        paranoid_tga::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_tga::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_tga::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_tga::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

impl Format for Tga {
    fn name(&self) -> &'static str {
        "tga"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/x-tga", "image/x-targa"]
    }

    fn magic(&self) -> Magic {
        Magic::Extension(&["tga", "tpic", "icb", "vda", "vst"], valid_header)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_tga::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized TGA"))?;
        limits.check(stored)?;
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc: None })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let image = paranoid_tga::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the TGA changed between probe and decode"));
        }
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test helpers build small files from known values"
)]
mod tests {
    use super::Tga;
    use cartouche_format::{Channels, Extent, Format, FormatError, Limits};

    /// A TGA header for `image_type`, `w`×`h`, `bits`, `descriptor`, and an optional colour map
    /// (`first`, entries of `map_bits`), then `body`.
    fn tga(
        image_type: u8,
        w: u16,
        h: u16,
        bits: u8,
        descriptor: u8,
        map: Option<(u16, u8, &[u8])>,
        body: &[u8],
    ) -> Vec<u8> {
        let mut v = vec![0, u8::from(map.is_some()), image_type];
        let (first, map_bits, entries) = map.unwrap_or((0, 0, &[]));
        let len =
            if map_bits == 0 { 0 } else { entries.len() as u16 / u16::from(map_bits.div_ceil(8)) };
        v.extend_from_slice(&first.to_le_bytes());
        v.extend_from_slice(&len.to_le_bytes());
        v.push(map_bits);
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&[bits, descriptor]);
        v.extend_from_slice(entries);
        v.extend_from_slice(body);
        v
    }

    fn decode(data: &[u8]) -> Result<(Channels, Vec<u8>), FormatError> {
        let info = Tga.probe(data, Limits::default())?;
        Tga.decode(data, &info, info.stored, Limits::default()).map(|r| (r.channels, r.pixels))
    }

    #[test]
    fn the_header_must_be_consistent_or_the_file_is_not_a_tga() {
        let valid = |t: u8, bits: u8, map: Option<(u16, u8, &[u8])>, d: u8| {
            super::valid_header(&tga(t, 1, 1, bits, d, map, &[]))
        };
        let map: &[u8] = &[0, 0, 0];
        assert!(valid(1, 8, Some((0, 24, map)), 0), "mapped with a map");
        assert!(!valid(1, 8, None, 0), "mapped without a map");
        assert!(!valid(1, 24, Some((0, 24, map)), 0), "mapped with 24-bit indices");
        assert!(!valid(1, 8, Some((0, 8, &[0])), 0), "an 8-bit colour map");
        assert!(valid(2, 24, None, 0) && valid(2, 15, None, 0) && valid(2, 32, None, 0));
        assert!(!valid(2, 8, None, 0), "true colour at 8 bits");
        assert!(valid(3, 8, None, 0) && valid(3, 16, None, 0));
        assert!(!valid(3, 24, None, 0), "grey at 24 bits");
        assert!(!valid(2, 24, None, 0x40), "reserved descriptor bits");
        assert!(!valid(4, 24, None, 0), "an unknown image type");
        assert!(
            valid(9, 8, Some((0, 24, map)), 0) && valid(10, 24, None, 0) && valid(11, 8, None, 0)
        );
    }

    #[test]
    fn a_file_cut_short_is_marked() {
        let read = |data: &[u8]| {
            let info = Tga.probe(data, Limits::default()).unwrap();
            Tga.decode(data, &info, info.stored, Limits::default()).unwrap()
        };
        // Two rows from the top, blue first.
        let whole = tga(2, 1, 2, 24, 0x20, None, &[1, 2, 3, 4, 5, 6]);
        let all = read(&whole);
        assert_eq!((all.extent, &all.pixels[..]), (Extent::Whole, &[3, 2, 1, 6, 5, 4][..]));
        let part = read(&whole[..whole.len() - 3]);
        assert_eq!((part.extent, &part.pixels[..3]), (Extent::Damaged, &[3, 2, 1][..]));
    }

    #[test]
    fn only_a_tga_extension_and_a_valid_header_are_accepted() {
        let file = tga(2, 1, 1, 24, 0, None, &[0, 0, 0]);
        assert!(!Tga.magic().matches(&file), "never by content alone");
        assert!(Tga.magic().matches_named(&file, Some("tga")));
        assert!(!Tga.magic().matches_named(&file, Some("png")));
        assert!(!Tga.magic().matches_named(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", Some("tga")));
        assert_eq!(decode(&tga(2, 4, 4, 24, 0, None, &[0; 5])), Err(FormatError::Truncated));
        let huge = tga(2, u16::MAX, u16::MAX, 24, 0, None, &[]);
        assert!(Tga.magic().matches_named(&huge, Some("tga")), "refused by its size, not unknown");
        assert!(matches!(decode(&huge), Err(FormatError::TooLarge { .. })));
        assert!(decode(&tga(2, 0, 4, 24, 0, None, &[])).is_err());
    }
}
