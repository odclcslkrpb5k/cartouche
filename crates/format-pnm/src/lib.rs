//! PNM (docs/plan.md §5): PBM, PGM and PPM in ASCII (P1–P3) and binary (P4–P6), and PAM (P7),
//! through paranoid-pnm: our owner's own decoder (plan §11, 2026-12-23), no `unsafe`, its work
//! metered. Samples of any maxval come as 8 bits. A file cut short is shown as far as it goes.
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
pub struct Pnm;

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The head of a PNM file: `P1`..`P7`, then whitespace.
fn looks_like_pnm(head: &[u8]) -> bool {
    matches!(head, [b'P', b'1'..=b'7', next, ..] if is_space(*next))
}

/// Our limits, in paranoid-pnm's terms, work included.
fn their_limits(limits: Limits) -> paranoid_pnm::Limits {
    paranoid_pnm::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_pnm::Error) -> FormatError {
    match e {
        paranoid_pnm::Error::Truncated => FormatError::Truncated,
        paranoid_pnm::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_pnm::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_pnm::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_pnm::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

impl Format for Pnm {
    fn name(&self) -> &'static str {
        "pnm"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &[
            "image/x-portable-anymap",
            "image/x-portable-bitmap",
            "image/x-portable-graymap",
            "image/x-portable-pixmap",
            "image/x-portable-arbitrarymap",
        ]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_pnm)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_pnm::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized PNM"))?;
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
        let image = paranoid_pnm::decode(data, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        let count = image.raster.channels().count();
        let raster =
            Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the PNM changed between probe and decode"));
        }
        if image.complete { Ok(raster) } else { raster.cut_short() }
    }
}

#[cfg(test)]
mod tests {
    use super::Pnm;
    use cartouche_format::{Channels, Format, FormatError, Limits};

    fn decode(data: &[u8]) -> Result<(Channels, Vec<u8>), FormatError> {
        let info = Pnm.probe(data, Limits::default())?;
        Pnm.decode(data, &info, info.stored, Limits::default()).map(|r| (r.channels, r.pixels))
    }

    #[test]
    fn a_maxval_of_256_takes_two_bytes_a_sample() {
        // 256 of 256 is white; read as one byte a sample it would be 1 of 256, then 0.
        let (_, px) = decode(b"P5\n2 1\n256\n\x01\x00\x00\x80").unwrap();
        assert_eq!(px, [255, 255, 255, 128, 128, 128]);
        let (_, half) = decode(b"P5\n2 1\n256\n\x01\x00").unwrap();
        assert_eq!(half[..3], [255, 255, 255], "two bytes are one sample, not two");
    }

    #[test]
    fn ascii_and_binary_bitmaps_have_one_as_black() {
        assert_eq!(decode(b"P1\n# c\n3 1\n101").unwrap().1, [0, 0, 0, 255, 255, 255, 0, 0, 0]);
        // P4, 10 wide: two bytes a row; 0b1000_0000 0b0100_0000 -> x=0 and x=9 black.
        let (_, px) = decode(b"P4 10 1\n\x80\x40").unwrap();
        assert_eq!(
            px.chunks(3).map(|p| p[0]).collect::<Vec<_>>(),
            [0, 255, 255, 255, 255, 255, 255, 255, 255, 0]
        );
    }

    #[test]
    fn grey_and_colour_scale_to_eight_bits() {
        assert_eq!(decode(b"P2 2 1 4\n0 4").unwrap().1, [0, 0, 0, 255, 255, 255]);
        assert_eq!(decode(b"P3 1 1 255 1 2 3").unwrap().1, [1, 2, 3]);
        assert_eq!(decode(b"P5 1 1 255\n\x80").unwrap().1, [128, 128, 128]);
        // 16-bit: 0x8000 of 65535 is 128.
        assert_eq!(decode(b"P6 1 1 65535\n\x80\x00\xff\xff\x00\x00").unwrap().1, [128, 255, 0]);
        // maxval 2: 1 of 2 rounds to 128.
        assert_eq!(decode(b"P5 1 1 2\n\x01").unwrap().1, [128, 128, 128]);
    }

    #[test]
    fn pam_with_alpha() {
        let pam = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n\x01\x02\x03\x80";
        assert_eq!(decode(pam).unwrap(), (Channels::Rgba, vec![1, 2, 3, 128]));
        let ga = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 2\nMAXVAL 255\nTUPLTYPE GRAYSCALE_ALPHA\nENDHDR\n\x10\x20";
        assert_eq!(decode(ga).unwrap(), (Channels::Rgba, vec![16, 16, 16, 32]));
    }

    #[test]
    fn every_standard_pam_tuple_type() {
        // BLACKANDWHITE types have MAXVAL 1 (Netpbm's PAM specification).
        let pam = |tuple: &str, depth: u8, body: &[u8]| {
            let maxval = if tuple.starts_with("BLACKANDWHITE") { 1 } else { 255 };
            let mut v = format!(
                "P7\nWIDTH 1\nHEIGHT 1\nDEPTH {depth}\nMAXVAL {maxval}\nTUPLTYPE {tuple}\nENDHDR\n"
            )
            .into_bytes();
            v.extend_from_slice(body);
            decode(&v).unwrap()
        };
        assert_eq!(
            pam("BLACKANDWHITE", 1, &[1]),
            (Channels::Rgb, vec![255, 255, 255]),
            "1 is white in PAM"
        );
        assert_eq!(pam("BLACKANDWHITE_ALPHA", 2, &[0, 1]), (Channels::Rgba, vec![0, 0, 0, 255]));
        assert_eq!(pam("GRAYSCALE", 1, &[9]), (Channels::Rgb, vec![9, 9, 9]));
        assert_eq!(pam("RGB", 3, &[1, 2, 3]), (Channels::Rgb, vec![1, 2, 3]));
    }

    #[test]
    fn short_or_bad_files_are_errors() {
        let shown = decode(b"P6 2 1 255\n\x01\x02\x03\x04").map(|(_, pixels)| pixels);
        assert_eq!(shown.map(|p| p[..3].to_vec()), Ok(vec![1, 2, 3]), "as far as it goes");
        assert_eq!(decode(b"P6 2 2 255\n"), Err(FormatError::Truncated), "nothing to show");
        assert_eq!(decode(b"P2 2 1 255\n7").unwrap().1[..3], [7, 7, 7]);
        assert!(decode(b"P5 1 1 0\n\x00").is_err());
        assert!(decode(b"P5 1 1 70000\n\x00").is_err());
        assert!(decode(b"P5 99999999999 1 255\n").is_err());
        assert!(
            decode(b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nTUPLTYPE CMYK\nENDHDR\n").is_err()
        );
        assert!(!Pnm.magic().matches(b"P8 1 1"));
        assert!(!Pnm.magic().matches(b"PK\x03\x04"));
        assert!(Pnm.magic().matches(b"P6\n"));
    }
}
