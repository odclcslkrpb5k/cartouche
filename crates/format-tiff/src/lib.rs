//! TIFF (docs/plan.md §5), through the `tiff` crate with its `deflate` and `lzw` features
//! (`PackBits` and uncompressed are built in). Strips and tiles, 8 and 16 bits a sample.
//!
//! On top of what the crate does: the full-resolution page is chosen, not a reduced-resolution
//! one (`NewSubfileType` bit 0, plan §5 "Pages"); `WhiteIsZero` grey is inverted; associated (premultiplied) alpha is divided out; CMYK is converted
//! naively (no profile); 16-bit samples are rounded to 8. Orientation comes from the TIFF tag
//! itself, the ICC profile from its tag. Refused, by name: JPEG compression (it would need a
//! second JPEG decoder, `zune-jpeg`; M3 decision), palette images (the crate refuses them),
//! `YCbCr`, CIE Lab, floating-point samples.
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
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;
use tiff::{ColorType, TiffError};

// The workspace pins half to 2.4.1: tiff accepts it, and from 2.5 on half pulls in zerocopy and
// a proc macro (docs/dependencies.md).
use half as _;

#[derive(Debug)]
pub struct Tiff;

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a non-exhaustive upstream enum: truncation, limits and unsupported features are told \
              apart, everything else is a corrupt file"
)]
fn error(e: &TiffError) -> FormatError {
    match e {
        TiffError::IoError(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            FormatError::Truncated
        }
        TiffError::LimitsExceeded => FormatError::TooLarge { width: 0, height: 0 },
        TiffError::UnsupportedError(_) => FormatError::Unsupported("a TIFF feature"),
        _ => FormatError::Corrupt("not a valid TIFF"),
    }
}

fn decoder(data: &[u8], limits: Limits) -> Result<Decoder<Cursor<&[u8]>>, FormatError> {
    let mut caps = tiff::decoder::Limits::default();
    // 16-bit RGBA of the largest image Cartouche accepts; the crate's own intermediate buffers
    // keep their defaults.
    caps.decoding_buffer_size =
        usize::try_from(limits.max_pixels.saturating_mul(8)).unwrap_or(usize::MAX);
    let d = Decoder::new(Cursor::new(data)).map_err(|e| error(&e))?;
    Ok(d.with_limits(caps))
}

/// Moves `d` to the first page that is not a reduced-resolution copy (`NewSubfileType` bit 0).
fn full_resolution(d: &mut Decoder<Cursor<&[u8]>>) -> Result<(), FormatError> {
    loop {
        let kind: u32 = d.find_tag_unsigned(Tag::NewSubfileType).ok().flatten().unwrap_or(0);
        if kind & 1 == 0 || !d.more_images() {
            return Ok(());
        }
        d.next_image().map_err(|e| error(&e))?;
    }
}

fn size_of(d: &mut Decoder<Cursor<&[u8]>>) -> Result<Size, FormatError> {
    let (w, h) = d.dimensions().map_err(|e| error(&e))?;
    Size::new(w, h).ok_or(FormatError::Corrupt("zero-sized TIFF"))
}

/// A 16-bit sample as 8 bits, rounded.
fn to8(v: u16) -> u8 {
    u8::try_from(u32::from(v).saturating_mul(255).saturating_add(32_767) / 65_535)
        .unwrap_or(u8::MAX)
}

/// `c` with its premultiplied alpha `a` divided out, rounded.
fn unpremultiply(c: u8, a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    let v = u32::from(c)
        .saturating_mul(255)
        .saturating_add(u32::from(a) / 2)
        .checked_div(u32::from(a))
        .unwrap_or(0);
    u8::try_from(v.min(255)).unwrap_or(u8::MAX)
}

/// Every sample, already 8 bits, as RGB or RGBA pixels for `colour`.
#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a non-exhaustive upstream enum: the colour types handled are named, the rest refused"
)]
fn to_rgb(
    colour: ColorType,
    samples: Vec<u8>,
    photometric: u16,
    associated: bool,
) -> Result<(Channels, Vec<u8>), FormatError> {
    let pixels: (Channels, Vec<u8>) = match colour {
        ColorType::Gray(8 | 16) => {
            let invert = photometric == 0;
            (
                Channels::Rgb,
                samples
                    .iter()
                    .flat_map(|&l| {
                        let l = if invert { !l } else { l };
                        [l, l, l]
                    })
                    .collect(),
            )
        }
        // Grey with alpha: tiff 0.11 reports two grey samples as Multiband (for compatibility,
        // its comment says), and GrayA otherwise.
        ColorType::GrayA(8 | 16) | ColorType::Multiband { bit_depth: 8 | 16, num_samples: 2 } => (
            Channels::Rgba,
            samples
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|&[l, a]| {
                    let l = if photometric == 0 { !l } else { l };
                    let l = if associated { unpremultiply(l, a) } else { l };
                    [l, l, l, a]
                })
                .collect(),
        ),
        ColorType::RGB(8 | 16) => (Channels::Rgb, samples),
        ColorType::RGBA(8 | 16) => {
            let mut px = samples;
            if associated {
                for p in px.as_chunks_mut::<4>().0 {
                    let a = p[3];
                    for c in p.iter_mut().take(3) {
                        *c = unpremultiply(*c, a);
                    }
                }
            }
            (Channels::Rgba, px)
        }
        ColorType::CMYK(8 | 16) => (
            Channels::Rgb,
            samples
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[c, m, y, k]| {
                    let ink = |v: u8| {
                        u8::try_from(u32::from(!v).saturating_mul(u32::from(!k)) / 255).unwrap_or(0)
                    };
                    [ink(c), ink(m), ink(y)]
                })
                .collect(),
        ),
        ColorType::YCbCr(_) => return Err(FormatError::Unsupported("YCbCr TIFF")),
        _ => return Err(FormatError::Unsupported("a TIFF colour type")),
    };
    Ok(pixels)
}

impl Format for Tiff {
    fn name(&self) -> &'static str {
        "tiff"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/tiff"]
    }

    fn magic(&self) -> Magic {
        // Little-endian ("II*\0") or big-endian ("MM\0*"); BigTIFF uses 43 instead of 42.
        Magic::Content(|head| {
            matches!(head.get(..4), Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+"))
        })
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let mut d = decoder(data, limits)?;
        full_resolution(&mut d)?;
        let stored = size_of(&mut d)?;
        limits.check(stored)?;
        let orientation = d
            .find_tag_unsigned::<u16>(Tag::Orientation)
            .ok()
            .flatten()
            .and_then(Orientation::from_exif)
            .unwrap_or(Orientation::Identity);
        let icc = d.find_tag(Tag::IccProfile).ok().flatten().and_then(|v| v.into_u8_vec().ok());
        Ok(ImageInfo { stored, orientation, icc, note: None })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let mut d = decoder(data, limits)?;
        full_resolution(&mut d)?;
        let size = size_of(&mut d)?;
        if size != info.stored {
            return Err(FormatError::Corrupt("the TIFF changed between probe and decode"));
        }
        if d.find_tag_unsigned::<u16>(Tag::Compression)
            .ok()
            .flatten()
            .is_some_and(|c| matches!(c, 6 | 7))
        {
            return Err(FormatError::Unsupported("JPEG-compressed TIFF"));
        }
        // tiff 0.11 refuses palette images before any sample is read: said by name here.
        if d.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation).ok().flatten() == Some(3) {
            return Err(FormatError::Unsupported("palette TIFF"));
        }
        let colour = d.colortype().map_err(|e| error(&e))?;
        let photometric: u16 =
            d.find_tag_unsigned(Tag::PhotometricInterpretation).ok().flatten().unwrap_or(1);
        let associated = d
            .find_tag_unsigned_vec::<u16>(Tag::ExtraSamples)
            .ok()
            .flatten()
            .is_some_and(|v| v.first() == Some(&1));
        // Every sample as 8 bits.
        let samples: Vec<u8> = match d.read_image().map_err(|e| error(&e))? {
            DecodingResult::U8(v) => v,
            DecodingResult::U16(v) => v.into_iter().map(to8).collect(),
            DecodingResult::U32(_) | DecodingResult::U64(_) => {
                return Err(FormatError::Unsupported("32- or 64-bit integer TIFF samples"));
            }
            DecodingResult::F16(_) | DecodingResult::F32(_) | DecodingResult::F64(_) => {
                return Err(FormatError::Unsupported("floating-point TIFF"));
            }
            DecodingResult::I8(_)
            | DecodingResult::I16(_)
            | DecodingResult::I32(_)
            | DecodingResult::I64(_) => {
                return Err(FormatError::Unsupported("signed TIFF samples"));
            }
        };
        let (channels, pixels) = to_rgb(colour, samples, photometric, associated)?;
        Raster::new(size, channels, pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::{to8, unpremultiply};

    #[test]
    fn sixteen_bits_round_to_eight_and_alpha_divides_out() {
        assert_eq!((to8(0), to8(0x8000), to8(0xffff)), (0, 128, 255));
        assert_eq!(unpremultiply(64, 128), 128);
        assert_eq!(unpremultiply(10, 0), 0);
        assert_eq!(unpremultiply(255, 255), 255);
    }
}
