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

/// jpeg-decoder's output side at a DCT scale of `eighths`/8: `ceil(len * eighths / 8)`.
fn scaled(len: u32, eighths: u32) -> u32 {
    len.saturating_mul(eighths).div_ceil(8)
}

/// The smallest DCT scale (in eighths: 1, 2, 4 or 8) at which both sides cover `hint`, or
/// reach the full size where the hint asks for more.
fn scale_for(width: u32, height: u32, hint: Size) -> u32 {
    let (want_w, want_h) = (hint.width().min(width), hint.height().min(height));
    [1, 2, 4]
        .into_iter()
        .find(|&e| scaled(width, e) >= want_w && scaled(height, e) >= want_h)
        .unwrap_or(8)
}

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
        // jpeg-decoder ignores DCT scaling for lossless JPEG and returns native-endian samples
        // of up to 16 bits: refused clearly until M3 handles it, rather than shown as noise (M2
        // review).
        if info.coding_process == jpeg_decoder::CodingProcess::Lossless {
            return Err(FormatError::Unsupported("lossless JPEG"));
        }
        let orientation = decoder
            .exif_data()
            .and_then(cartouche_metadata::exif_orientation)
            .or_else(|| decoder.xmp_data().and_then(cartouche_metadata::xmp_orientation))
            .unwrap_or(Orientation::Identity);
        Ok(ImageInfo { stored, orientation, icc: decoder.icc_profile(), note: None })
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
        // The scale is chosen here, requiring both axes to cover the hint (M2 review), and it
        // is requested on the longer axis alone, the other set to u16::MAX: jpeg-decoder takes
        // the first scale at which *either* axis meets its request, so a request on both axes
        // let a short axis win (a 1792x1 image decoded at 224x1 for a full-size hint; M3
        // fuzzing). On the longer axis the scaled sizes strictly increase from 2 pixels up, so
        // the scale asked for is the scale given; if not (tiny images), decode at full size.
        let (sw, sh) = (info.stored.width(), info.stored.height());
        let eighths = scale_for(sw, sh, hint);
        let request = |e: u32| {
            let clamp = |v: u32| u16::try_from(v).unwrap_or(u16::MAX).max(1);
            if sw >= sh {
                (clamp(scaled(sw, e)), u16::MAX)
            } else {
                (u16::MAX, clamp(scaled(sh, e)))
            }
        };
        let (rw, rh) = request(eighths);
        let (ow, oh) = decoder.scale(rw, rh).map_err(|e| error(&e))?;
        if u32::from(ow) < hint.width().min(sw) || u32::from(oh) < hint.height().min(sh) {
            let (fw, fh) = request(8);
            decoder.scale(fw, fh).map_err(|e| error(&e))?;
        }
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
    fn the_scale_covers_both_axes_of_the_hint() {
        use super::{scale_for, scaled};
        use cartouche_format::Size;
        let s = |w, h| Size::new(w, h).unwrap();
        // The review's case: either-axis would pick 1/8 (height 1 meets 1), giving width 500.
        assert_eq!(scale_for(4000, 3, s(1916, 1)), 4);
        assert!(scaled(4000, 4) >= 1916);
        // A ±1 px case: 801x800 at a 201x201 hint needs 1/2 (4 eighths: 401x400), not 1/4
        // (201x200, one row short).
        assert_eq!(scale_for(801, 800, s(201, 201)), 4);
        assert_eq!(scale_for(4000, 3000, s(1344, 1008)), 4);
        assert_eq!(scale_for(4000, 3000, s(4000, 3000)), 8);
        assert_eq!(scale_for(64, 48, s(1, 1)), 1);
    }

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
