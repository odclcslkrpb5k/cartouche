//! BMP (docs/plan.md §5): Windows and OS/2 bitmaps, through paranoid-bmp: our owner's own decoder
//! (plan §11, 2026-12-23), no `unsafe`, held to BMP Suite's pictures, its work metered.
//!
//! Every depth to 32 bits, bit fields of any width, RLE4, RLE8 and OS/2's RLE24, and the ICC
//! profile a V5 header holds. Refused, by name: a JPEG or PNG inside, fax packing, 64 bits a pixel.
//! A file cut short is shown as far as it goes. The fourth byte of a pixel without bit fields is
//! padding here, but alpha in an icon (paranoid-ico).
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
pub struct Bmp;

fn looks_like_bmp(head: &[u8]) -> bool {
    // OS/2's second header may be any length from 16 to 64 bytes.
    let header_size = head.get(14..18).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    head.starts_with(b"BM") && matches!(header_size, Some(12 | 16..=64 | 108 | 124))
}

/// Our limits, in paranoid-bmp's terms, work included.
fn their_limits(limits: Limits) -> paranoid_bmp::Limits {
    paranoid_bmp::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_bmp::Error) -> FormatError {
    match e {
        paranoid_bmp::Error::Truncated => FormatError::Truncated,
        paranoid_bmp::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_bmp::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_bmp::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_bmp::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_bmp::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

impl Format for Bmp {
    fn name(&self) -> &'static str {
        "bmp"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/bmp", "image/x-bmp", "image/x-ms-bmp"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_bmp)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_bmp::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized BMP"))?;
        limits.check(stored)?;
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
        let image = paranoid_bmp::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the BMP changed between probe and decode"));
        }
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "test helpers build small files from known values"
)]
mod tests {
    use super::{Bmp, looks_like_bmp};
    use cartouche_format::{Extent, Format, FormatError, Limits};

    /// A BMP one pixel wide and `rows` high, `bits` a pixel, of this header length and packing.
    fn bmp(len: u32, rows: u32, bits: u16, packing: u32, body: &[u8]) -> Vec<u8> {
        let mut v = b"BM\0\0\0\0\0\0\0\0".to_vec();
        v.extend_from_slice(&(14 + len).to_le_bytes());
        for n in [len, 1, rows] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(&packing.to_le_bytes());
        v.resize(14 + len as usize, 0);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn every_header_length_there_is_is_recognised_and_no_other() {
        let known = |len: u32| {
            let mut data = bmp(40, 1, 24, 0, &[]);
            data[14..18].copy_from_slice(&len.to_le_bytes());
            looks_like_bmp(&data)
        };
        for len in [12, 16, 40, 52, 56, 64, 108, 124] {
            assert!(known(len), "{len}");
        }
        for len in [0, 11, 13, 15, 65, 107, 125] {
            assert!(!known(len), "{len}");
        }
        assert!(!looks_like_bmp(b"BMW makes cars and motorcycles"));
    }

    #[test]
    fn a_file_cut_short_is_marked_and_what_is_not_read_is_named() {
        let read = |data: &[u8]| {
            let info = Bmp.probe(data, Limits::default())?;
            Bmp.decode(data, &info, info.stored, Limits::default())
        };
        let whole = bmp(40, 2, 24, 0, &[1, 2, 3, 0, 4, 5, 6, 0]);
        let raster = read(&whole).unwrap();
        // Rows are stored from the bottom, colours blue first.
        assert_eq!((raster.extent, &raster.pixels[..]), (Extent::Whole, &[6, 5, 4, 3, 2, 1][..]));
        let part = read(&whole[..whole.len() - 4]).unwrap();
        assert_eq!((part.extent, &part.pixels[3..]), (Extent::Damaged, &[3, 2, 1][..]));
        assert!(matches!(read(&bmp(40, 1, 0, 5, &[0; 8])), Err(FormatError::Unsupported(_))));
    }
}
