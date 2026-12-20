//! TIFF (docs/plan.md §5), through the `tiff` crate with its `deflate` and `lzw` features
//! (`PackBits` and uncompressed are built in). Strips and tiles, 8 and 16 bits a sample.
//!
//! On top of what the crate does: the full-resolution page is chosen, not a reduced-resolution
//! one (`NewSubfileType` bit 0, plan §5 "Pages"); `WhiteIsZero` grey is inverted; associated (premultiplied) alpha is divided out; CMYK is converted
//! naively (no profile); 16-bit samples are rounded to 8. Orientation comes from the TIFF tag
//! itself, the ICC profile from its tag. Palette images, which the crate refuses, are read
//! through a copy whose pages say grey (`palette_as_grey`): the crate reads the colour indices
//! as grey samples, and they are looked up in the `ColorMap` here. Refused, by name: JPEG
//! compression (it would need a second JPEG decoder, `zune-jpeg`; M3 decision), `YCbCr`, CIE
//! Lab, floating-point samples.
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

/// The integer of `N` bytes at `at`, in the file's byte order.
fn bytes_at<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn u16_at(data: &[u8], at: usize, le: bool) -> Option<u16> {
    bytes_at(data, at).map(if le { u16::from_le_bytes } else { u16::from_be_bytes })
}

fn u32_at(data: &[u8], at: usize, le: bool) -> Option<u32> {
    bytes_at(data, at).map(if le { u32::from_le_bytes } else { u32::from_be_bytes })
}

fn u64_at(data: &[u8], at: usize, le: bool) -> Option<u64> {
    bytes_at(data, at).map(if le { u64::from_le_bytes } else { u64::from_be_bytes })
}

/// A copy of `data` in which every page of the main chain that says "RGB palette"
/// (`PhotometricInterpretation` 3) says "grey, black is zero" (1) instead, so the crate reads its
/// colour indices as grey samples. `None` when the file cannot be walked or has no such page.
/// At most 64 pages are walked, so a chain that loops ends.
fn palette_as_grey(data: &[u8]) -> Option<Vec<u8>> {
    // TIFF 6.0 numbers: tag 262 is PhotometricInterpretation, field type 3 is SHORT, and value 3
    // means a palette (section 8).
    const PHOTOMETRIC: u16 = 262;
    const SHORT: u16 = 3;
    const PALETTE: u16 = 3;
    let le = match data.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    // BigTIFF (43): eight-byte counts and offsets, 20-byte entries with the value at 12.
    let big = u16_at(data, 2, le)? == 43;
    let (count_len, entry_len, value_at) = if big { (8, 20, 12) } else { (2, 12, 8) };
    let offset =
        |at: usize| if big { u64_at(data, at, le) } else { u32_at(data, at, le).map(u64::from) };
    let mut out = data.to_vec();
    let mut changed = false;
    let mut ifd = offset(if big { 8 } else { 4 })?;
    for _ in 0..64 {
        let at = usize::try_from(ifd).ok()?;
        if at == 0 {
            break;
        }
        let count = if big { u64_at(data, at, le)? } else { u64::from(u16_at(data, at, le)?) };
        let count = usize::try_from(count).ok()?;
        let first = at.checked_add(count_len)?;
        for i in 0..count {
            let entry = first.checked_add(i.checked_mul(entry_len)?)?;
            let value = entry.checked_add(value_at)?;
            if u16_at(data, entry, le)? == PHOTOMETRIC
                && u16_at(data, entry.checked_add(2)?, le)? == SHORT
                && u16_at(data, value, le)? == PALETTE
            {
                let grey = if le { 1u16.to_le_bytes() } else { 1u16.to_be_bytes() };
                out.get_mut(value..value.checked_add(2)?)?.copy_from_slice(&grey);
                changed = true;
            }
        }
        ifd = offset(first.checked_add(count.checked_mul(entry_len)?)?)?;
    }
    changed.then_some(out)
}

/// RGB pixels for a palette page read as grey: its `bits`-bit indices (`samples`, rows packed
/// to whole bytes below 8 bits) looked up in `map`, the `ColorMap` tag (every red, then every
/// green, then every blue, 16 bits each). As libtiff reads it: the high byte of each entry
/// (writers scale by 256 or by 257), or the entry itself when every entry is below 256 (old
/// writers' 8-bit maps, libtiff's `checkcmap`).
fn from_palette(
    samples: &DecodingResult,
    bits: u8,
    width: u32,
    map: &[u16],
) -> Result<Vec<u8>, FormatError> {
    let entries = 1usize.checked_shl(u32::from(bits)).unwrap_or(0);
    if bits == 0 || bits > 16 || map.len() != entries.saturating_mul(3) {
        return Err(FormatError::Corrupt("a TIFF palette of the wrong length"));
    }
    let width = usize::try_from(width).unwrap_or(usize::MAX);
    let indices: Vec<usize> = match (samples, bits) {
        (DecodingResult::U8(v), 8) => v.iter().map(|&i| usize::from(i)).collect(),
        (DecodingResult::U16(v), 16) => v.iter().map(|&i| usize::from(i)).collect(),
        (DecodingResult::U8(v), 1 | 2 | 4) => {
            // Each row starts on a byte; the first pixel in the high bits (FillOrder 1).
            let (shifts, mask): (&[u32], u8) = match bits {
                1 => (&[7, 6, 5, 4, 3, 2, 1, 0], 1),
                2 => (&[6, 4, 2, 0], 3),
                _ => (&[4, 0], 15),
            };
            let row = width.div_ceil(shifts.len());
            v.chunks(row.max(1))
                .flat_map(|r| {
                    r.iter()
                        .flat_map(|&byte| {
                            shifts
                                .iter()
                                .map(move |&s| usize::from(byte.checked_shr(s).unwrap_or(0) & mask))
                        })
                        .take(width)
                })
                .collect()
        }
        _ => return Err(FormatError::Unsupported("a palette TIFF of this depth")),
    };
    let eight_bit = map.iter().all(|&v| v < 256);
    let to8 = |v: u16| {
        let [high, low] = v.to_be_bytes();
        if eight_bit { low } else { high }
    };
    let (red, rest) = map.split_at(entries);
    let (green, blue) = rest.split_at(entries);
    indices
        .into_iter()
        .map(|i| match (red.get(i), green.get(i), blue.get(i)) {
            (Some(&r), Some(&g), Some(&b)) => Ok([to8(r), to8(g), to8(b)]),
            _ => Err(FormatError::Corrupt("a TIFF palette index out of range")),
        })
        .collect::<Result<Vec<[u8; 3]>, _>>()
        .map(Vec::into_flattened)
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
        Ok(ImageInfo { stored, orientation, icc })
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
        // tiff 0.11 refuses palette images: read through a copy whose pages say grey.
        if d.find_tag_unsigned::<u16>(Tag::PhotometricInterpretation).ok().flatten() == Some(3) {
            let map = d
                .find_tag_unsigned_vec::<u16>(Tag::ColorMap)
                .ok()
                .flatten()
                .ok_or(FormatError::Corrupt("a palette TIFF without its palette"))?;
            let grey = palette_as_grey(data)
                .ok_or(FormatError::Corrupt("a palette TIFF whose pages could not be walked"))?;
            let mut d = decoder(&grey, limits)?;
            full_resolution(&mut d)?;
            if size_of(&mut d)? != size {
                return Err(FormatError::Corrupt("the TIFF changed between probe and decode"));
            }
            let ColorType::Gray(bits) = d.colortype().map_err(|e| error(&e))? else {
                return Err(FormatError::Unsupported("a palette TIFF with extra samples"));
            };
            let samples = d.read_image().map_err(|e| error(&e))?;
            let pixels = from_palette(&samples, bits, size.width(), &map)?;
            return Raster::new(size, Channels::Rgb, pixels);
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
    use super::{from_palette, palette_as_grey, to8, unpremultiply};
    use cartouche_format::FormatError;
    use tiff::decoder::DecodingResult;

    /// A TIFF of one page holding only `entries` (tag, type, a single short value), classic or
    /// `BigTIFF`, in either byte order.
    fn tiff(le: bool, big: bool, entries: &[(u16, u16, u16)]) -> Vec<u8> {
        let u16b = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut out = Vec::from(if le { *b"II" } else { *b"MM" });
        if big {
            out.extend(u16b(43));
            out.extend(u16b(8));
            out.extend(u16b(0));
            out.extend(if le { 16u64.to_le_bytes() } else { 16u64.to_be_bytes() });
            let count = u64::try_from(entries.len()).unwrap();
            out.extend(if le { count.to_le_bytes() } else { count.to_be_bytes() });
        } else {
            out.extend(u16b(42));
            out.extend(if le { 8u32.to_le_bytes() } else { 8u32.to_be_bytes() });
            out.extend(u16b(u16::try_from(entries.len()).unwrap()));
        }
        for &(tag, kind, value) in entries {
            out.extend(u16b(tag));
            out.extend(u16b(kind));
            if big {
                out.extend(if le { 1u64.to_le_bytes() } else { 1u64.to_be_bytes() });
                out.extend(u16b(value));
                out.extend([0; 6]);
            } else {
                out.extend(if le { 1u32.to_le_bytes() } else { 1u32.to_be_bytes() });
                out.extend(u16b(value));
                out.extend([0; 2]);
            }
        }
        out.extend(if big { vec![0; 8] } else { vec![0; 4] });
        out
    }

    #[test]
    fn only_a_palette_photometric_entry_is_rewritten_to_grey() {
        for (le, big) in [(true, false), (false, false), (true, true), (false, true)] {
            // Compression and ResolutionUnit also hold a SHORT 3, and one Photometric entry is a
            // LONG: none of them is the palette entry.
            let with = |photometric| {
                tiff(le, big, &[(259, 3, 3), (262, 4, 3), (262, 3, photometric), (296, 3, 3)])
            };
            assert_eq!(palette_as_grey(&with(3)), Some(with(1)), "le={le} big={big}");
            assert_eq!(palette_as_grey(&with(2)), None, "no palette page: le={le} big={big}");
        }
        assert_eq!(palette_as_grey(b"XX*\0\x08\0\0\0"), None);
    }

    /// A `bits`-bit palette whose red entries are `red`, green and blue zero.
    fn map(bits: u8, red: &[u16]) -> Vec<u16> {
        let n = 1usize.checked_shl(u32::from(bits)).unwrap();
        let mut m = vec![0; n.checked_mul(3).unwrap()];
        m[..red.len()].copy_from_slice(red);
        m
    }

    fn reds(pixels: &[u8]) -> Vec<u8> {
        pixels.chunks(3).map(|p| p[0]).collect()
    }

    #[test]
    fn palette_indices_at_every_depth_are_looked_up() {
        // Two bits, five pixels a row: 0 1 2 3 | 1, the row padded to a byte.
        let two = from_palette(
            &DecodingResult::U8(vec![0x1b, 0x40]),
            2,
            5,
            &map(2, &[0, 0x100, 0x2ff, 0xff00]),
        );
        assert_eq!(reds(&two.unwrap()), [0, 1, 2, 255, 1]);
        let sixteen =
            from_palette(&DecodingResult::U16(vec![0, 65_535]), 16, 2, &map(16, &[0x1200]));
        let mut last = map(16, &[0x1200]);
        last[65_535] = 0xab00;
        let sixteen_last = from_palette(&DecodingResult::U16(vec![0, 65_535]), 16, 2, &last);
        assert_eq!(reds(&sixteen.unwrap()), [0x12, 0]);
        assert_eq!(reds(&sixteen_last.unwrap()), [0x12, 0xab]);
    }

    #[test]
    fn an_old_eight_bit_palette_is_read_as_is_and_256_is_sixteen_bit() {
        let old =
            from_palette(&DecodingResult::U8(vec![1, 2, 3]), 8, 3, &map(8, &[0, 10, 255, 255]));
        assert_eq!(reds(&old.unwrap()), [10, 255, 255]);
        // 256 the largest entry: a 16-bit map, its high byte 1 (not the low byte, 0).
        let new = from_palette(&DecodingResult::U8(vec![1]), 8, 1, &map(8, &[0, 256]));
        assert_eq!(reds(&new.unwrap()), [1]);
    }

    #[test]
    fn a_palette_of_the_wrong_length_or_depth_is_corrupt() {
        let corrupt = Some(FormatError::Corrupt("a TIFF palette of the wrong length"));
        let short = from_palette(&DecodingResult::U8(vec![0]), 8, 1, &[0; 3 * 255]);
        assert_eq!(short.err(), corrupt);
        assert_eq!(from_palette(&DecodingResult::U8(vec![0]), 0, 1, &[0; 3]).err(), corrupt);
        let wide = from_palette(&DecodingResult::U16(vec![0]), 17, 1, &vec![0; 3 << 17]);
        assert_eq!(wide.err(), corrupt);
    }

    #[test]
    fn sixteen_bits_round_to_eight_and_alpha_divides_out() {
        assert_eq!((to8(0), to8(0x8000), to8(0xffff)), (0, 128, 255));
        assert_eq!(unpremultiply(64, 128), 128);
        assert_eq!(unpremultiply(10, 0), 0);
        assert_eq!(unpremultiply(255, 255), 255);
    }
}
