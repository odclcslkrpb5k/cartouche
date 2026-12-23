//! QOI, the "Quite OK Image" format (docs/plan.md §5), through paranoid-qoi: our owner's own decoder
//! (plan §11, 2026-12-23), no `unsafe`, its work metered. A file cut short is shown as far as it goes.
//!
//! The colour-space byte (sRGB or linear) is ignored: QOI files are sRGB in practice, as other
//! viewers take them.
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
pub struct Qoi;

/// Our limits, in paranoid-qoi's terms, work included.
fn their_limits(limits: Limits) -> paranoid_qoi::Limits {
    paranoid_qoi::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_qoi::Error) -> FormatError {
    match e {
        paranoid_qoi::Error::Truncated => FormatError::Truncated,
        paranoid_qoi::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_qoi::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_qoi::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_qoi::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

impl Format for Qoi {
    fn name(&self) -> &'static str {
        "qoi"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/qoi", "image/x-qoi"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"qoif")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_qoi::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized QOI"))?;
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
        let image = paranoid_qoi::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the QOI changed between probe and decode"));
        }
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
mod tests {
    use super::Qoi;
    use cartouche_format::{Channels, Format, FormatError, Limits, Size};

    /// A header for `w`×`h` with `channels`, then `ops`, then the end marker.
    fn qoi(w: u32, h: u32, channels: u8, ops: &[u8]) -> Vec<u8> {
        let mut v = b"qoif".to_vec();
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[channels, 0]);
        v.extend_from_slice(ops);
        v.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        v
    }

    fn decode(data: &[u8]) -> Result<(Channels, Vec<u8>), FormatError> {
        let info = Qoi.probe(data, Limits::default())?;
        Qoi.decode(data, &info, info.stored, Limits::default()).map(|r| (r.channels, r.pixels))
    }

    #[test]
    fn every_op_decodes_as_the_specification_says() {
        // RGB(10,20,30); DIFF +1,-1,+0 (0b01_11_01_10); LUMA dg=+5, then 0x7a: dr-dg=-1
        // (7 - 8), db-dg=+2 (10 - 8);
        // INDEX of the first pixel; RUN of 2.
        // (10·3 + 20·5 + 30·7 + 255·11) mod 64 = 3145 mod 64 = 9.
        let first_slot = 9;
        let ops = [0xfe, 10, 20, 30, 0b0111_0110, 0x80 | (5 + 32), 0x7a, first_slot, 0xc1];
        let (channels, px) = decode(&qoi(6, 1, 3, &ops)).unwrap();
        assert_eq!(channels, Channels::Rgb);
        assert_eq!(px, [10, 20, 30, 11, 19, 30, 15, 24, 37, 10, 20, 30, 10, 20, 30, 10, 20, 30]);
    }

    #[test]
    fn rgba_and_wrapping_arithmetic() {
        // RGBA(255, 0, 0, 128), then DIFF +1,-2,+0: red wraps to 0, green to 254.
        let (channels, px) = decode(&qoi(2, 1, 4, &[0xff, 255, 0, 0, 128, 0b0111_0010])).unwrap();
        assert_eq!(channels, Channels::Rgba);
        assert_eq!(px, [255, 0, 0, 128, 0, 254, 0, 128]);
    }

    #[test]
    fn short_streams_and_bad_headers_are_errors() {
        assert_eq!(decode(&qoi(4, 4, 3, &[0xfe, 1, 2])), Err(FormatError::Truncated));
        assert!(decode(&qoi(1, 1, 5, &[0xc0])).is_err());
        assert!(decode(&qoi(0, 1, 3, &[0xc0])).is_err());
        assert!(decode(b"qoif").is_err());
        let huge = qoi(100_000, 100_000, 4, &[]);
        assert!(matches!(Qoi.probe(&huge, Limits::default()), Err(FormatError::TooLarge { .. })));
        assert_eq!(
            Qoi.probe(&qoi(3, 2, 3, &[]), Limits::default()).unwrap().stored,
            Size::new(3, 2).unwrap()
        );
    }
}
