//! BMP (docs/plan.md §5): Windows and OS/2 bitmaps. Our own decoder, no dependencies.
//!
//! Every DIB header size (core 12, info 40, OS/2 64, V2 52, V3 56, V4 108, V5 124); 1, 4 and
//! 8 bits with a palette, 16 and 32 bits with or without bit fields, 24 bits; RLE8 and RLE4;
//! bottom-up and top-down rows. JPEG and PNG inside a BMP are refused.
//!
//! 32-bit pixels without bit fields are opaque in a file (their fourth byte is padding, as
//! Pillow and Windows read it) but carry alpha in an icon ([`decode_dib`]). Reads outside data,
//! so it carries the no-panic lint block (docs/plan.md §7).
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
    Raster, Size, reserved, units, zeroed,
};

#[derive(Debug)]
pub struct Bmp;

// The answer for any file whose structure is wrong for a BMP, where no more is worth saying.
const BAD: FormatError = FormatError::Corrupt("not a valid BMP");
// Work per pixel written and per byte of data read, in Meter units (crates/formats/tests/meter.rs).
const PIXEL_WORK: u64 = 8;
const BYTE_WORK: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    Rgb,
    Rle8,
    Rle4,
    BitFields,
}

/// A parsed DIB header and palette.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dib {
    size: Size,
    top_down: bool,
    bits: u16,
    compression: Compression,
    /// Red, green, blue, alpha masks (alpha 0 when absent).
    masks: [u32; 4],
    palette: Vec<[u8; 3]>,
    /// Where the DIB header and palette end, from its start.
    end: usize,
}

/// The head of a BMP file: `BM`, and a DIB header size that exists.
fn looks_like_bmp(head: &[u8]) -> bool {
    let header_size = head.get(14..18).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    head.starts_with(b"BM") && matches!(header_size, Some(12 | 40 | 52 | 56 | 64 | 108 | 124))
}

/// Parses the DIB header at the start of `dib`. In an icon, the height counts the AND mask too.
fn parse_dib(dib: &[u8], icon: bool) -> Result<Dib, FormatError> {
    let mut r = ByteReader::new(dib);
    let header_len = r.u32_le()?;
    let (width, height, bits, compression_code, colours_used, core) = if header_len == 12 {
        let (w, h) = (i32::from(r.u16_le()?), i32::from(r.u16_le()?));
        let _planes = r.u16_le()?;
        (w, h, r.u16_le()?, 0, 0, true)
    } else if matches!(header_len, 40 | 52 | 56 | 64 | 108 | 124) {
        let (w, h) = (r.i32_le()?, r.i32_le()?);
        let _planes = r.u16_le()?;
        let bits = r.u16_le()?;
        let compression = r.u32_le()?;
        let _image_size = r.u32_le()?;
        let _resolution = (r.u32_le()?, r.u32_le()?);
        let used = r.u32_le()?;
        let _important = r.u32_le()?;
        (w, h, bits, compression, used, false)
    } else {
        return Err(FormatError::Unsupported("a BMP header of unknown size"));
    };
    let compression = match (compression_code, bits) {
        (0, _) => Compression::Rgb,
        (1, 8) => Compression::Rle8,
        (2, 4) => Compression::Rle4,
        (3 | 6, 16 | 32) => Compression::BitFields,
        (4 | 5, _) => return Err(FormatError::Unsupported("JPEG or PNG inside a BMP")),
        _ => return Err(BAD),
    };
    if !matches!(bits, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(FormatError::Unsupported("a BMP bit depth other than 1, 4, 8, 16, 24 or 32"));
    }
    // Masks: in the header from V2 on; after a 40-byte header when it says BITFIELDS (12 bytes,
    // 16 with ALPHABITFIELDS); defaults otherwise.
    let mut masks = match bits {
        16 => [0x7c00, 0x03e0, 0x001f, 0],
        _ => [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0],
    };
    let mut end = usize::try_from(header_len).map_err(|_e| BAD)?;
    if compression == Compression::BitFields {
        let mut m = ByteReader::at(dib, 40)?;
        masks = [m.u32_le()?, m.u32_le()?, m.u32_le()?, 0];
        if header_len >= 56 || compression_code == 6 {
            masks[3] = m.u32_le()?;
        }
        if header_len == 40 {
            end = m.position();
        }
    }
    if masks.iter().any(|m| m.count_ones() > 8 && *m != 0) {
        return Err(FormatError::Unsupported("BMP bit fields wider than 8 bits"));
    }
    let top_down = height < 0;
    let mut rows = height.unsigned_abs();
    if icon {
        rows /= 2;
    }
    let size =
        Size::new(width.unsigned_abs(), rows).ok_or(FormatError::Corrupt("zero-sized BMP"))?;
    if width < 0 {
        return Err(BAD);
    }
    let mut palette = Vec::new();
    if bits <= 8 {
        let max = 1u32 << bits;
        let count = if colours_used == 0 || colours_used > max { max } else { colours_used };
        let entry = if core { 3 } else { 4 };
        let mut p = ByteReader::at(dib, end)?;
        for _ in 0..count {
            let bgr = p.take(entry)?;
            palette.push([
                *bgr.get(2).unwrap_or(&0),
                *bgr.get(1).unwrap_or(&0),
                *bgr.first().unwrap_or(&0),
            ]);
        }
        end = p.position();
    }
    Ok(Dib { size, top_down, bits, compression, masks, palette, end })
}

/// `value`'s field under `mask`, scaled to 8 bits, rounded.
fn field(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 255;
    }
    let max = (1u32 << mask.count_ones()).saturating_sub(1).max(1);
    let v = (value & mask) >> mask.trailing_zeros();
    u8::try_from(v.saturating_mul(255).saturating_add(max / 2).checked_div(max).unwrap_or(0))
        .unwrap_or(u8::MAX)
}

/// The palette indices of an RLE8 or RLE4 stream, bottom-up rows of `width`; pixels the stream
/// skips stay index 0.
fn rle(stream: &[u8], size: Size, four: bool) -> Result<Vec<u8>, FormatError> {
    let (width, height) = (
        usize::try_from(size.width()).map_err(|_e| BAD)?,
        usize::try_from(size.height()).map_err(|_e| BAD)?,
    );
    let mut out = zeroed(width.checked_mul(height).ok_or(BAD)?, size)?;
    let (mut x, mut y) = (0usize, 0usize);
    let mut r = ByteReader::new(stream);
    let mut put = |x: &mut usize, y: usize, index: u8| {
        if *x < width
            && let Some(p) = y
                .checked_mul(width)
                .and_then(|row| row.checked_add(*x))
                .and_then(|i| out.get_mut(i))
        {
            *p = index;
        }
        *x = x.saturating_add(1);
    };
    while y < height {
        let (count, value) = (r.u8()?, r.u8()?);
        if count > 0 {
            for i in 0..count {
                let index =
                    if four { if i % 2 == 0 { value >> 4 } else { value & 0x0f } } else { value };
                put(&mut x, y, index);
            }
            continue;
        }
        match value {
            0 => (x, y) = (0, y.saturating_add(1)),
            1 => break,
            2 => {
                let (dx, dy) = (r.u8()?, r.u8()?);
                x = x.saturating_add(usize::from(dx));
                y = y.saturating_add(usize::from(dy));
            }
            n => {
                let bytes = if four { usize::from(n).div_ceil(2) } else { usize::from(n) };
                let run = r.take(bytes)?;
                for i in 0..usize::from(n) {
                    let byte = run.get(if four { i / 2 } else { i }).copied().unwrap_or(0);
                    let index =
                        if four { if i % 2 == 0 { byte >> 4 } else { byte & 0x0f } } else { byte };
                    put(&mut x, y, index);
                }
                // Absolute runs are padded to a 16-bit boundary.
                if bytes % 2 == 1 {
                    r.skip(1)?;
                }
            }
        }
    }
    Ok(out)
}

/// Bytes per stored row, each padded to four. Uncompressed rows must all be in `raster` before a
/// buffer is made for them; run-length data has no such bound, since an end-of-bitmap code may
/// leave the rest of a large image blank.
fn stride(dib: &Dib, raster: &[u8], width: usize, height: usize) -> Result<usize, FormatError> {
    let stride = usize::from(dib.bits)
        .checked_mul(width)
        .ok_or(BAD)?
        .div_ceil(32)
        .checked_mul(4)
        .ok_or(BAD)?;
    if matches!(dib.compression, Compression::Rgb | Compression::BitFields)
        && stride.checked_mul(height).is_none_or(|need| need > raster.len())
    {
        return Err(FormatError::Truncated);
    }
    Ok(stride)
}

/// The pixels of `dib`, whose raster is `raster`, top-down, as RGB or RGBA. `alpha32`: whether
/// a 32-bit pixel without bit fields has alpha (icons) or padding (files).
fn pixels(dib: &Dib, raster: &[u8], alpha32: bool) -> Result<(Channels, Vec<u8>), FormatError> {
    let (width, height) = (
        usize::try_from(dib.size.width()).map_err(|_e| BAD)?,
        usize::try_from(dib.size.height()).map_err(|_e| BAD)?,
    );
    let has_alpha =
        dib.masks[3] != 0 || (dib.bits == 32 && dib.compression == Compression::Rgb && alpha32);
    let channels = if has_alpha { Channels::Rgba } else { Channels::Rgb };
    let per_pixel = channels.count();
    let colour = |index: u8| dib.palette.get(usize::from(index)).copied().unwrap_or([0, 0, 0]);
    let stride = stride(dib, raster, width, height)?;
    let indices = match dib.compression {
        Compression::Rle8 => Some(rle(raster, dib.size, false)?),
        Compression::Rle4 => Some(rle(raster, dib.size, true)?),
        Compression::Rgb | Compression::BitFields => None,
    };
    let mut out = zeroed(
        width.checked_mul(height).and_then(|p| p.checked_mul(per_pixel)).ok_or(BAD)?,
        dib.size,
    )?;
    for y in 0..height {
        // Rows are stored bottom-up unless the height was negative.
        let stored_row = if dib.top_down { y } else { height.saturating_sub(1).saturating_sub(y) };
        let row = if indices.is_none() {
            let start = stored_row.checked_mul(stride).ok_or(BAD)?;
            Some(
                raster
                    .get(start..start.checked_add(stride).ok_or(BAD)?)
                    .ok_or(FormatError::Truncated)?,
            )
        } else {
            None
        };
        for x in 0..width {
            let px: [u8; 4] = match (&indices, row) {
                (Some(idx), _) => {
                    let index_at =
                        stored_row.checked_mul(width).and_then(|r| r.checked_add(x)).ok_or(BAD)?;
                    let [r, g, b] = colour(idx.get(index_at).copied().unwrap_or(0));
                    [r, g, b, 255]
                }
                (None, Some(row)) => match dib.bits {
                    1 | 4 | 8 => {
                        let bit = x.checked_mul(usize::from(dib.bits)).ok_or(BAD)?;
                        let byte = row.get(bit / 8).copied().ok_or(FormatError::Truncated)?;
                        let shift =
                            8usize.saturating_sub(usize::from(dib.bits)).saturating_sub(bit % 8);
                        let mask =
                            u8::try_from((1u16 << dib.bits).saturating_sub(1)).unwrap_or(u8::MAX);
                        let [r, g, b] = colour((byte >> shift) & mask);
                        [r, g, b, 255]
                    }
                    24 => {
                        let at = x.checked_mul(3).ok_or(BAD)?;
                        match row.get(at..at.saturating_add(3)) {
                            Some(&[b, g, r]) => [r, g, b, 255],
                            _ => return Err(FormatError::Truncated),
                        }
                    }
                    16 | 32 => {
                        let bytes = usize::from(dib.bits / 8);
                        let at = x.checked_mul(bytes).ok_or(BAD)?;
                        let raw =
                            row.get(at..at.saturating_add(bytes)).ok_or(FormatError::Truncated)?;
                        let v = raw.iter().rev().fold(0u32, |acc, &b| (acc << 8) | u32::from(b));
                        let alpha = if dib.masks[3] != 0 {
                            field(v, dib.masks[3])
                        } else if has_alpha {
                            u8::try_from(v >> 24).unwrap_or(255)
                        } else {
                            255
                        };
                        [
                            field(v, dib.masks[0]),
                            field(v, dib.masks[1]),
                            field(v, dib.masks[2]),
                            alpha,
                        ]
                    }
                    _ => return Err(BAD),
                },
                (None, None) => return Err(BAD),
            };
            let at = y
                .checked_mul(width)
                .and_then(|r| r.checked_add(x))
                .and_then(|p| p.checked_mul(per_pixel))
                .ok_or(BAD)?;
            out.get_mut(at..at.saturating_add(per_pixel))
                .ok_or(BAD)?
                .copy_from_slice(px.get(..per_pixel).unwrap_or(&px));
        }
    }
    Ok((channels, out))
}

/// The size of the DIB that starts at `dib[0]` as an ICO or CUR entry (its height counts the
/// AND mask), from the first bytes of its header alone: no palette is read, so a directory of
/// many entries costs little. `decode_dib` gives a raster of this size or an error.
#[must_use]
pub fn dib_size(dib: &[u8]) -> Option<Size> {
    let mut r = ByteReader::new(dib);
    let (width, height) = match r.u32_le().ok()? {
        12 => (i32::from(r.u16_le().ok()?), i32::from(r.u16_le().ok()?)),
        40 | 52 | 56 | 64 | 108 | 124 => (r.i32_le().ok()?, r.i32_le().ok()?),
        _ => return None,
    };
    // A negative width is no DIB.
    Size::new(u32::try_from(width).ok()?, height.unsigned_abs() / 2)
}

/// Decodes a DIB that starts at `dib[0]` with its pixels right after its header and palette,
/// as in an ICO or CUR entry: the height counts an AND mask after the colours, which makes
/// pixels transparent unless the 32-bit colours carry alpha of their own.
///
/// # Errors
/// [`FormatError`] for a malformed or truncated DIB.
pub fn decode_dib(dib: &[u8], limits: Limits, meter: &mut Meter) -> Result<Raster, FormatError> {
    let d = parse_dib(dib, true)?;
    limits.check(d.size)?;
    // Two passes over the pixels: the colours, then the AND mask.
    charge(meter, d.size, dib.len())?;
    charge(meter, d.size, 0)?;
    let raster = dib.get(d.end..).ok_or(FormatError::Truncated)?;
    let (channels, mut px) = pixels(&d, raster, true)?;
    let (w, h) = (
        usize::try_from(d.size.width()).map_err(|_e| BAD)?,
        usize::try_from(d.size.height()).map_err(|_e| BAD)?,
    );
    let colour_stride =
        usize::from(d.bits).checked_mul(w).ok_or(BAD)?.div_ceil(32).checked_mul(4).ok_or(BAD)?;
    let mask_at = colour_stride.checked_mul(h).ok_or(BAD)?;
    let mask_stride = w.div_ceil(32).checked_mul(4).ok_or(BAD)?;
    let own_alpha = channels == Channels::Rgba && px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    if own_alpha {
        return Raster::new(d.size, Channels::Rgba, px);
    }
    // The AND mask: 1 is transparent. A missing mask leaves the icon opaque.
    let mask = raster.get(mask_at..).unwrap_or_default();
    let mut out = reserved(w.saturating_mul(h).saturating_mul(4), d.size)?;
    let n = channels.count();
    for y in 0..h {
        let stored_row = if d.top_down { y } else { h.saturating_sub(1).saturating_sub(y) };
        for x in 0..w {
            let at = y
                .checked_mul(w)
                .and_then(|r| r.checked_add(x))
                .and_then(|p| p.checked_mul(n))
                .ok_or(BAD)?;
            let rgb = px.get(at..at.saturating_add(3)).ok_or(BAD)?;
            let bit = stored_row.checked_mul(mask_stride).and_then(|r| r.checked_add(x / 8));
            let transparent = bit
                .and_then(|i| mask.get(i))
                .is_some_and(|b| (b >> 7usize.saturating_sub(x % 8)) & 1 == 1);
            out.extend_from_slice(rgb);
            out.push(if transparent { 0 } else { 255 });
        }
    }
    px.clear();
    Raster::new(d.size, Channels::Rgba, out)
}

/// Pays for decoding `size` from `bytes` of data, before any of it is done.
fn charge(meter: &mut Meter, size: Size, bytes: usize) -> Result<(), FormatError> {
    let pixels = usize::try_from(size.pixels()).unwrap_or(usize::MAX);
    meter.charge(units(pixels, PIXEL_WORK).saturating_add(units(bytes, BYTE_WORK)))
}

/// Decodes a BMP file, its work charged to `meter` before it is done.
///
/// # Errors
/// [`FormatError`] for a malformed, truncated or too costly file.
pub fn decode_metered(
    data: &[u8],
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let (dib, offset) = file_dib(data)?;
    limits.check(dib.size)?;
    charge(meter, dib.size, data.len())?;
    let raster = data.get(offset..).ok_or(FormatError::Truncated)?;
    let (channels, px) = pixels(&dib, raster, false)?;
    Raster::new(dib.size, channels, px)
}

/// The DIB in a BMP file and where its pixels start.
fn file_dib(data: &[u8]) -> Result<(Dib, usize), FormatError> {
    if !data.starts_with(b"BM") {
        return Err(FormatError::Corrupt("not a BMP file"));
    }
    let mut r = ByteReader::at(data, 10)?;
    let offset = usize::try_from(r.u32_le()?).map_err(|_e| BAD)?;
    let dib = parse_dib(data.get(14..).ok_or(FormatError::Truncated)?, false)?;
    Ok((dib, offset))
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
        let (dib, _offset) = file_dib(data)?;
        limits.check(dib.size)?;
        Ok(ImageInfo { stored: dib.size, orientation: Orientation::Identity, icc: None })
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
            return Err(FormatError::Corrupt("the BMP header changed between probe and decode"));
        }
        Ok(raster)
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
    use super::{Bmp, decode_dib, dib_size};
    use cartouche_format::{Channels, Format, FormatError, Limits, Meter, Size};

    /// A BMP file: a 40-byte info header for `w`×`h` at `bits`, `compression`, then `palette`
    /// (BGRA entries) and `raster`.
    fn bmp(
        w: i32,
        h: i32,
        bits: u16,
        compression: u32,
        palette: &[[u8; 4]],
        raster: &[u8],
    ) -> Vec<u8> {
        let offset = 14 + 40 + palette.len() as u32 * 4;
        let mut v = b"BM".to_vec();
        v.extend_from_slice(&(offset + raster.len() as u32).to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&offset.to_le_bytes());
        v.extend_from_slice(&40u32.to_le_bytes());
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&bits.to_le_bytes());
        v.extend_from_slice(&compression.to_le_bytes());
        v.extend_from_slice(&[0; 12]);
        v.extend_from_slice(&(palette.len() as u32).to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        for p in palette {
            v.extend_from_slice(p);
        }
        v.extend_from_slice(raster);
        v
    }

    fn decode(data: &[u8]) -> Result<(Channels, Vec<u8>), FormatError> {
        let info = Bmp.probe(data, Limits::default())?;
        Bmp.decode(data, &info, info.stored, Limits::default()).map(|r| (r.channels, r.pixels))
    }

    #[test]
    fn rows_are_bottom_up_unless_the_height_is_negative() {
        // 24-bit, 1x2: stored rows are (blue pixel, padding) then (red pixel, padding).
        let raster = [255, 0, 0, 0, 0, 0, 255, 0];
        assert_eq!(decode(&bmp(1, 2, 24, 0, &[], &raster)).unwrap().1, [255, 0, 0, 0, 0, 255]);
        assert_eq!(decode(&bmp(1, -2, 24, 0, &[], &raster)).unwrap().1, [0, 0, 255, 255, 0, 0]);
    }

    #[test]
    fn palettes_at_one_four_and_eight_bits() {
        let pal = [[0, 0, 0, 0], [255, 255, 255, 0], [0, 0, 255, 0]];
        // 1 bit, 3 wide: 0b101 -> white, black, white.
        let (_, px) = decode(&bmp(3, 1, 1, 0, &pal[..2], &[0b1010_0000, 0, 0, 0])).unwrap();
        assert_eq!(px, [255, 255, 255, 0, 0, 0, 255, 255, 255]);
        // 4 bits: indices 2 then 1.
        let (_, px) = decode(&bmp(2, 1, 4, 0, &pal, &[0x21, 0, 0, 0])).unwrap();
        assert_eq!(px, [255, 0, 0, 255, 255, 255]);
        let (_, px) = decode(&bmp(1, 1, 8, 0, &pal, &[2, 0, 0, 0])).unwrap();
        assert_eq!(px, [255, 0, 0]);
    }

    #[test]
    fn sixteen_bit_defaults_to_555_and_bit_fields_give_alpha() {
        // 0x7c00: full red in 5-5-5.
        assert_eq!(decode(&bmp(1, 1, 16, 0, &[], &[0x00, 0x7c, 0, 0])).unwrap().1, [255, 0, 0]);
        // 32-bit BI_RGB: the fourth byte is padding in a file.
        assert_eq!(
            decode(&bmp(1, 1, 32, 0, &[], &[1, 2, 3, 0])).unwrap(),
            (Channels::Rgb, vec![3, 2, 1])
        );
        // BITFIELDS with a V3-style alpha mask needs a 56-byte header; with masks after a
        // 40-byte header (RGB only) the result is opaque 5-6-5 here.
        let mut v = bmp(1, 1, 16, 3, &[], &[]);
        let masks: Vec<u8> =
            [0xf800u32, 0x07e0, 0x001f].iter().flat_map(|m| m.to_le_bytes()).collect();
        v.splice(54..54, masks);
        v[10] = 66; // the pixel data now starts 12 bytes later
        v.extend_from_slice(&[0xe0, 0x07, 0, 0]); // 0x07e0: full green
        assert_eq!(decode(&v).unwrap().1, [0, 255, 0]);
    }

    #[test]
    fn rle8_and_rle4_with_escapes() {
        let pal = [[0, 0, 0, 0], [255, 255, 255, 0], [0, 0, 255, 0]];
        // RLE8, 5x2. Row 0 (the bottom): 2x index 1, an absolute run of 3 [2, 1, 2] padded to
        // an even length, end of line. Row 1: 5x index 2, end of bitmap.
        let rle8 = [2, 1, 0, 3, 2, 1, 2, 0, 0, 0, 5, 2, 0, 1];
        let (_, px) = decode(&bmp(5, 2, 8, 1, &pal, &rle8)).unwrap();
        let (red, white) = ([255u8, 0, 0], [255u8, 255, 255]);
        assert_eq!(px[..15], [red, red, red, red, red].concat());
        assert_eq!(px[15..], [white, white, red, white, red].concat());
        // RLE4, 3x1: 3 pixels alternating 2,1,2.
        let (_, px) = decode(&bmp(3, 1, 4, 2, &pal, &[3, 0x21, 0, 1])).unwrap();
        assert_eq!(px, [255, 0, 0, 255, 255, 255, 255, 0, 0]);
    }

    #[test]
    fn rle4_absolute_runs_and_the_delta_escape() {
        let pal = [[0, 0, 0, 0], [255, 255, 255, 0], [0, 0, 255, 0]];
        // 5x2 RLE4. Row 0: absolute 5 [2,1,2,1,2] (3 bytes, padded to 4), end of line.
        // Row 1: delta (+2, +0), then 2x index 1 at x 2..3, end of bitmap.
        let rle4 = [0, 5, 0x21, 0x21, 0x20, 0, 0, 0, 0, 2, 2, 0, 2, 0x11, 0, 1];
        let (_, px) = decode(&bmp(5, 2, 4, 2, &pal, &rle4)).unwrap();
        let (red, white, black) = ([255u8, 0, 0], [255u8, 255, 255], [0u8, 0, 0]);
        // The top row is stored row 1: two skipped pixels stay index 0 (black).
        assert_eq!(px[..15], [black, black, white, white, black].concat());
        assert_eq!(px[15..], [red, white, red, white, red].concat());
    }

    #[test]
    fn unusual_headers_are_read_or_refused_by_name() {
        // JPEG or PNG inside a BMP.
        assert_eq!(
            decode(&bmp(1, 1, 24, 4, &[], &[0; 4])),
            Err(FormatError::Unsupported("JPEG or PNG inside a BMP"))
        );
        assert_eq!(
            decode(&bmp(1, 1, 24, 5, &[], &[0; 4])),
            Err(FormatError::Unsupported("JPEG or PNG inside a BMP"))
        );
        // Bit fields wider than 8 bits (a 10-bit red).
        let mut v = bmp(1, 1, 32, 3, &[], &[]);
        let masks: Vec<u8> = [0x3ff0_0000u32, 0x000f_fc00, 0x0000_03ff]
            .iter()
            .flat_map(|m| m.to_le_bytes())
            .collect();
        v.splice(54..54, masks);
        v[10] = 66;
        v.extend_from_slice(&[0; 4]);
        assert_eq!(decode(&v), Err(FormatError::Unsupported("BMP bit fields wider than 8 bits")));
        // The OS/2 core header (12 bytes) with a 3-byte palette.
        let mut core = b"BM".to_vec();
        core.extend_from_slice(&[0; 8]);
        core.extend_from_slice(&(14u32 + 12 + 6).to_le_bytes());
        core.extend_from_slice(&12u32.to_le_bytes());
        core.extend_from_slice(&[2, 0, 1, 0, 1, 0, 1, 0]); // 2x1, 1 plane, 1 bit
        core.extend_from_slice(&[0, 0, 0, 0, 0, 255]); // black, red (BGR)
        core.extend_from_slice(&[0b0100_0000, 0, 0, 0]);
        assert_eq!(decode(&core).unwrap().1, [0, 0, 0, 255, 0, 0]);
    }

    #[test]
    fn a_32_bit_icon_with_no_alpha_uses_its_mask_and_odd_widths_index_the_mask() {
        // 3x1 at 32 bits, every alpha 0: the AND mask decides (0b010: the middle is clear).
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&3i32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        dib.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0]);
        dib.extend_from_slice(&[0b0100_0000, 0, 0, 0]);
        let r = decode_dib(&dib, Limits::default(), &mut Meter::new(Limits::default())).unwrap();
        assert_eq!(r.pixels, [3, 2, 1, 255, 6, 5, 4, 0, 9, 8, 7, 255]);
    }

    #[test]
    fn icons_take_alpha_or_their_and_mask() {
        // A DIB for a 1x1 icon at 24 bits: height 2 (colours plus mask), mask bit set.
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&[0; 24]);
        dib.extend_from_slice(&[10, 20, 30, 0]); // the colour row
        dib.extend_from_slice(&[0x80, 0, 0, 0]); // the mask row: transparent
        let r = decode_dib(&dib, Limits::default(), &mut Meter::new(Limits::default())).unwrap();
        assert_eq!((r.channels, r.pixels), (Channels::Rgba, vec![30, 20, 10, 0]));
    }

    #[test]
    fn short_or_strange_files_are_errors() {
        assert_eq!(decode(&bmp(4, 4, 24, 0, &[], &[0; 10])), Err(FormatError::Truncated));
        assert!(decode(&bmp(1, 1, 24, 4, &[], &[0; 4])).is_err());
        assert!(decode(&bmp(1, 1, 7, 0, &[], &[0; 4])).is_err());
        assert!(decode(&bmp(0, 1, 24, 0, &[], &[0; 4])).is_err());
        assert!(Bmp.magic().matches(&bmp(1, 1, 24, 0, &[], &[0; 4])));
        assert!(!Bmp.magic().matches(b"BMxxxxxxxxxxxxxxxxxxxxxx"));
    }

    #[test]
    fn a_dibs_size_is_read_from_its_header_alone_as_decode_dib_gives_it() {
        let size = |w, h| Size::new(w, h);
        // A 40-byte header, 3 wide and 2 tall (4 rows with the mask), 32-bit: what decode_dib
        // gives, from the header alone.
        let mut dib = Vec::new();
        for n in [40u32, 3, 4] {
            dib.extend_from_slice(&n.to_le_bytes());
        }
        dib.extend_from_slice(&[1, 0, 32, 0]);
        dib.extend_from_slice(&[0; 24]);
        assert_eq!(dib_size(&dib), size(3, 2));
        dib.extend(std::iter::repeat_n(255, 3 * 2 * 4));
        dib.extend(std::iter::repeat_n(0, 4 * 2));
        let decoded = decode_dib(&dib, Limits::default(), &mut Meter::new(Limits::default()));
        assert_eq!(Some(decoded.unwrap().size), dib_size(&dib));
        // Top-down (negative height) is the same size; a negative width is no DIB.
        let mut top_down = dib.clone();
        top_down[8..12].copy_from_slice(&(-4i32).to_le_bytes());
        assert_eq!(dib_size(&top_down), size(3, 2));
        let mut backwards = dib.clone();
        backwards[4..8].copy_from_slice(&(-3i32).to_le_bytes());
        assert_eq!(dib_size(&backwards), None);
        // Every header length that has a 32-bit size, and the 12-byte core header's 16-bit one.
        for len in [52u32, 56, 64, 108, 124] {
            let mut other = dib.clone();
            other[..4].copy_from_slice(&len.to_le_bytes());
            assert_eq!(dib_size(&other), size(3, 2), "header of {len}");
        }
        let core = [12, 0, 0, 0, 5, 0, 6, 0];
        assert_eq!(dib_size(&core), size(5, 3));
        assert_eq!(dib_size(&[13, 0, 0, 0, 5, 0, 6, 0, 0, 0, 0, 0]), None, "an unknown header");
        assert_eq!(dib_size(&dib[..6]), None, "cut short");
    }
}
