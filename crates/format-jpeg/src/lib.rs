//! JPEG (docs/plan.md §4.3, §5), through `jpeg-decoder`, decoded at the largest DCT scale of 1/8,
//! 1/4, 1/2 or 1/1 that is at least the target: on real photos 1.7-2.8 times faster than a full
//! decode and resample, and by instruction count ahead of zune-jpeg on every file M0b measured,
//! progressive included.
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
};
use std::io::Cursor;

#[derive(Debug)]
pub struct Jpeg;

fn error(e: &jpeg_decoder::Error) -> FormatError {
    match e {
        jpeg_decoder::Error::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            FormatError::Truncated
        }
        jpeg_decoder::Error::Io(_) => FormatError::Corrupt("unreadable JPEG data"),
        jpeg_decoder::Error::Format(_) => FormatError::Corrupt("not a valid JPEG"),
        jpeg_decoder::Error::Unsupported(_) => FormatError::Unsupported("a JPEG coding feature"),
        jpeg_decoder::Error::Internal(_) => FormatError::Corrupt("the JPEG decoder failed"),
    }
}

/// A decoder that has read the headers, and what they say.
type Header<'a> = (jpeg_decoder::Decoder<Cursor<&'a [u8]>>, jpeg_decoder::ImageInfo);

fn header(data: &[u8]) -> Result<Header<'_>, FormatError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(data));
    decoder.read_info().map_err(|e| error(&e))?;
    let info = decoder.info().ok_or(FormatError::Corrupt("a JPEG without a frame header"))?;
    Ok((decoder, info))
}

impl Format for Jpeg {
    fn name(&self) -> &'static str {
        "jpeg"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/jpeg"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"\xff\xd8\xff")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let (decoder, info) = header(data)?;
        let stored = Size::new(u32::from(info.width), u32::from(info.height))
            .ok_or(FormatError::Corrupt("zero-sized JPEG"))?;
        limits.check(stored)?;
        if info.pixel_format == jpeg_decoder::PixelFormat::CMYK32 {
            return Err(FormatError::Unsupported("CMYK JPEG"));
        }
        let orientation = decoder
            .exif_data()
            .and_then(cartouche_metadata::exif_orientation)
            .or_else(|| decoder.xmp_data().and_then(cartouche_metadata::xmp_orientation))
            .unwrap_or(Orientation::Identity);
        Ok(ImageInfo { stored, orientation, icc: decoder.icc_profile() })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let (mut decoder, _) = header(data)?;
        let clamp = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
        decoder.scale(clamp(hint.width()), clamp(hint.height())).map_err(|e| error(&e))?;
        let pixels = decoder.decode().map_err(|e| error(&e))?;
        let out = decoder.info().ok_or(FormatError::Corrupt("a JPEG without a frame header"))?;
        let size = Size::new(u32::from(out.width), u32::from(out.height))
            .ok_or(FormatError::Corrupt("zero-sized JPEG output"))?;
        let rgb = match out.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => pixels,
            jpeg_decoder::PixelFormat::L8 => pixels.iter().flat_map(|&l| [l, l, l]).collect(),
            // 16-bit lossless grey, big-endian: the high byte (M3 keeps the precision).
            jpeg_decoder::PixelFormat::L16 => {
                pixels.as_chunks::<2>().0.iter().flat_map(|&[h, _]| [h, h, h]).collect()
            }
            jpeg_decoder::PixelFormat::CMYK32 => return Err(FormatError::Unsupported("CMYK JPEG")),
        };
        Raster::new(size, Channels::Rgb, rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::Jpeg;
    use cartouche_format::{Format, FormatError, Limits};

    #[test]
    fn magic_is_soi_then_a_marker() {
        assert!(Jpeg.magic().matches(b"\xff\xd8\xff\xe0"));
        assert!(!Jpeg.magic().matches(b"\xff\xd8\x00"));
    }

    #[test]
    fn a_bare_soi_is_truncated_and_garbage_is_refused() {
        assert_eq!(Jpeg.probe(b"\xff\xd8", Limits::default()), Err(FormatError::Truncated));
        assert!(Jpeg.probe(b"\xff\xd8\xff\xc0junk", Limits::default()).is_err());
    }
}
