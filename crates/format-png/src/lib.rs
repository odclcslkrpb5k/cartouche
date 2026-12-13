//! PNG (docs/plan.md §5), through the `png` crate. The first frame of an APNG is shown until M6.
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
pub struct Png;

/// The `png` crate's own allocation cap: our pixel limit as 16-bit RGBA, plus headroom.
fn png_limits(limits: Limits) -> png::Limits {
    let bytes = limits.max_pixels.saturating_mul(8).saturating_add(64 << 20);
    png::Limits { bytes: usize::try_from(bytes).unwrap_or(usize::MAX) }
}

fn error(e: &png::DecodingError) -> FormatError {
    match e {
        png::DecodingError::IoError(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            FormatError::Truncated
        }
        png::DecodingError::IoError(_) => FormatError::Corrupt("unreadable PNG data"),
        png::DecodingError::Format(_) => FormatError::Corrupt("not a valid PNG"),
        png::DecodingError::Parameter(_) => FormatError::Unsupported("a PNG feature"),
        png::DecodingError::LimitsExceeded => FormatError::TooLarge { width: 0, height: 0 },
    }
}

fn reader(data: &[u8], limits: Limits) -> Result<png::Reader<Cursor<&[u8]>>, FormatError> {
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), png_limits(limits));
    // Palettes and low bit depths to 8-bit, tRNS to alpha; 16-bit to 8 (M3 keeps the precision).
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.read_info().map_err(|e| error(&e))
}

impl Format for Png {
    fn name(&self) -> &'static str {
        "png"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/png", "image/apng"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"\x89PNG\r\n\x1a\n")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let r = reader(data, limits)?;
        let info = r.info();
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized PNG"))?;
        limits.check(stored)?;
        let orientation = info
            .exif_metadata
            .as_deref()
            .and_then(cartouche_metadata::exif_orientation)
            .unwrap_or(Orientation::Identity);
        Ok(ImageInfo {
            stored,
            orientation,
            icc: info.icc_profile.as_deref().map(<[u8]>::to_vec),
            note: None,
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
        let mut r = reader(data, limits)?;
        let len = r.output_buffer_size().ok_or(FormatError::TooLarge {
            width: info.stored.width(),
            height: info.stored.height(),
        })?;
        let mut buf = vec![0u8; len];
        let frame = r.next_frame(&mut buf).map_err(|e| error(&e))?;
        buf.truncate(frame.buffer_size());
        let size = Size::new(frame.width, frame.height)
            .ok_or(FormatError::Corrupt("zero-sized PNG frame"))?;
        let (channels, pixels) = match frame.color_type {
            png::ColorType::Rgb => (Channels::Rgb, buf),
            png::ColorType::Rgba => (Channels::Rgba, buf),
            png::ColorType::Grayscale => {
                (Channels::Rgb, buf.iter().flat_map(|&l| [l, l, l]).collect())
            }
            png::ColorType::GrayscaleAlpha => (
                Channels::Rgba,
                buf.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect(),
            ),
            png::ColorType::Indexed => {
                return Err(FormatError::Unsupported("an unexpanded PNG palette"));
            }
        };
        Raster::new(size, channels, pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::Png;
    use cartouche_format::{Format, FormatError, Limits};

    #[test]
    fn magic_is_the_png_signature() {
        assert!(Png.magic().matches(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!Png.magic().matches(b"\xff\xd8\xff"));
    }

    #[test]
    fn a_bare_signature_is_truncated_and_garbage_is_corrupt() {
        assert_eq!(Png.probe(b"\x89PNG\r\n\x1a\n", Limits::default()), Err(FormatError::Truncated));
        assert!(matches!(
            Png.probe(b"\x89PNG\r\n\x1a\n\0\0\0\x0dXXXXjunkjunkjunkjunk", Limits::default()),
            Err(FormatError::Corrupt(_))
        ));
    }
}
