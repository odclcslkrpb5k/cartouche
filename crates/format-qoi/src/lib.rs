//! QOI, the "Quite OK Image" format (docs/plan.md §5): our own decoder of the one-page
//! specification (qoiformat.org, v1.0). No dependencies.
//!
//! Reads outside data, so it carries the no-panic lint block (docs/plan.md §7). The colour-space
//! byte (sRGB or linear) is read and ignored: QOI files are sRGB in practice, as other viewers
//! assume.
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
    ByteReader, Channels, Format, FormatError, ImageInfo, Limits, Magic, Meter, Orientation,
    Raster, Size, fits, reserved, units,
};

#[derive(Debug)]
pub struct Qoi;

// The QOI specification's header: the magic, then width and height (4 bytes each), channels and
// colour space (1 byte each), 14 bytes in all.
const MAGIC: &[u8] = b"qoif";
const HEADER_LEN: usize = 14;
// The most pixels one byte of QOI data gives: QOI_OP_RUN, one byte, repeats a pixel up to 62
// times (the specification's run lengths 1 to 62).
const PIXELS_PER_BYTE: u64 = 62;
// Work per pixel written and per byte of data read, in Meter units (crates/formats/tests/meter.rs).
const PIXEL_WORK: u64 = 4;
const BYTE_WORK: u64 = 2;

/// The header's size and channel count.
fn header(data: &[u8]) -> Result<(Size, Channels), FormatError> {
    let mut r = ByteReader::new(data);
    if r.take(4)? != MAGIC {
        return Err(FormatError::Corrupt("not a QOI file"));
    }
    let (width, height) = (r.u32_be()?, r.u32_be()?);
    let channels = match r.u8()? {
        3 => Channels::Rgb,
        4 => Channels::Rgba,
        _ => return Err(FormatError::Corrupt("a QOI channel count other than 3 or 4")),
    };
    if r.u8()? > 1 {
        return Err(FormatError::Corrupt("a QOI colour space other than 0 or 1"));
    }
    let size = Size::new(width, height).ok_or(FormatError::Corrupt("zero-sized QOI"))?;
    Ok((size, channels))
}

/// The index slot of a pixel: (r·3 + g·5 + b·7 + a·11) mod 64.
fn slot([r, g, b, a]: [u8; 4]) -> usize {
    let sum = u32::from(r)
        .wrapping_mul(3)
        .wrapping_add(u32::from(g).wrapping_mul(5))
        .wrapping_add(u32::from(b).wrapping_mul(7))
        .wrapping_add(u32::from(a).wrapping_mul(11));
    usize::try_from(sum & 63).unwrap_or(0)
}

/// `value` plus a signed `delta` stored with a bias, wrapping as the specification says.
fn biased(value: u8, field: u8, bias: u8) -> u8 {
    value.wrapping_add(field).wrapping_sub(bias)
}

fn decode_pixels(data: &[u8], size: Size, channels: Channels) -> Result<Vec<u8>, FormatError> {
    let n = channels.count();
    let total = usize::try_from(size.pixels())
        .map_err(|_e| FormatError::TooLarge { width: size.width(), height: size.height() })?;
    let len = total
        .checked_mul(n)
        .ok_or(FormatError::TooLarge { width: size.width(), height: size.height() })?;
    let mut out = reserved(len, size)?;
    let mut r = ByteReader::at(data, HEADER_LEN)?;
    let mut index = [[0u8; 4]; 64];
    let mut px: [u8; 4] = [0, 0, 0, 255];
    let mut run = 0u8;
    while out.len() < len {
        if run > 0 {
            run = run.saturating_sub(1);
        } else {
            let b1 = r.u8()?;
            match b1 {
                0xfe => {
                    let [red, green, blue] = [r.u8()?, r.u8()?, r.u8()?];
                    px = [red, green, blue, px[3]];
                }
                0xff => px = [r.u8()?, r.u8()?, r.u8()?, r.u8()?],
                _ => match b1 >> 6 {
                    0 => px = *index.get(usize::from(b1 & 0x3f)).unwrap_or(&px),
                    1 => {
                        let [red, green, blue, alpha] = px;
                        px = [
                            biased(red, (b1 >> 4) & 3, 2),
                            biased(green, (b1 >> 2) & 3, 2),
                            biased(blue, b1 & 3, 2),
                            alpha,
                        ];
                    }
                    2 => {
                        let b2 = r.u8()?;
                        let dg = (b1 & 0x3f).wrapping_sub(32);
                        let [red, green, blue, alpha] = px;
                        px = [
                            biased(red.wrapping_add(dg), b2 >> 4, 8),
                            green.wrapping_add(dg),
                            biased(blue.wrapping_add(dg), b2 & 0x0f, 8),
                            alpha,
                        ];
                    }
                    // A run of (b1 & 0x3f) + 1: this pixel and `run` more.
                    _ => run = b1 & 0x3f,
                },
            }
            if let Some(entry) = index.get_mut(slot(px)) {
                *entry = px;
            }
        }
        out.extend_from_slice(px.get(..n).unwrap_or(&px));
    }
    out.truncate(len);
    Ok(out)
}

/// Decodes a QOI file, its work charged to `meter` before it is done.
///
/// # Errors
/// [`FormatError`] for a malformed, truncated or too costly file.
pub fn decode_metered(
    data: &[u8],
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let (size, channels) = header(data)?;
    limits.check(size)?;
    fits(data.get(HEADER_LEN..).unwrap_or_default(), size, PIXELS_PER_BYTE)?;
    let pixels = usize::try_from(size.pixels()).unwrap_or(usize::MAX);
    meter.charge(units(pixels, PIXEL_WORK).saturating_add(units(data.len(), BYTE_WORK)))?;
    Raster::new(size, channels, decode_pixels(data, size, channels)?)
}

impl Format for Qoi {
    fn name(&self) -> &'static str {
        "qoi"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/qoi", "image/x-qoi"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(MAGIC)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let (stored, _channels) = header(data)?;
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
        let raster = decode_metered(data, limits, &mut Meter::new(limits))?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the QOI header changed between probe and decode"));
        }
        Ok(raster)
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
