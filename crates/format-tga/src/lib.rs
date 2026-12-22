//! TGA (docs/plan.md §5): Truevision TGA 2.0. Our own decoder, no dependencies.
//!
//! TGA has no signature, so it is accepted only when the file's extension says so and the
//! whole header validates ([`Magic::Extension`]). Colour-mapped, true-colour and grey images,
//! raw or run-length encoded (packets may cross rows, as the specification allows), every
//! origin. 32-bit pixels carry alpha; 16-bit pixels carry it when the descriptor gives one
//! alpha bit. Reads outside data, so it carries the no-panic lint block (docs/plan.md §7).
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
    Raster, Size, fits, units, zeroed,
};

#[derive(Debug)]
pub struct Tga;

// The answer for any file whose structure is wrong for a TGA, where no more is worth saying.
const BAD: FormatError = FormatError::Corrupt("not a valid TGA");
// The most pixels one byte of run-length data gives: a packet of a count byte and one pixel of
// at least one byte repeats it up to 128 times (TGA 2.0 specification, image types 9 to 11).
const RLE_PIXELS_PER_BYTE: u64 = 64;
// Work per pixel written and per byte of data read, in Meter units (crates/formats/tests/meter.rs).
const PIXEL_WORK: u64 = 6;
const BYTE_WORK: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Mapped,
    True,
    Grey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    size: Size,
    kind: Kind,
    rle: bool,
    bits: u8,
    map_first: u16,
    map_len: u16,
    map_bits: u8,
    alpha_bits: u8,
    right_to_left: bool,
    top_down: bool,
    /// Where the colour map starts.
    map_at: usize,
}

fn header(data: &[u8]) -> Result<Header, FormatError> {
    let mut r = ByteReader::new(data);
    let id_len = r.u8()?;
    let map_type = r.u8()?;
    let image_type = r.u8()?;
    let (map_first, map_len, map_bits) = (r.u16_le()?, r.u16_le()?, r.u8()?);
    let _origin = (r.u16_le()?, r.u16_le()?);
    let (width, height) = (r.u16_le()?, r.u16_le()?);
    let (bits, descriptor) = (r.u8()?, r.u8()?);
    let (kind, rle) = match image_type {
        1 => (Kind::Mapped, false),
        2 => (Kind::True, false),
        3 => (Kind::Grey, false),
        9 => (Kind::Mapped, true),
        10 => (Kind::True, true),
        11 => (Kind::Grey, true),
        _ => return Err(BAD),
    };
    let valid = match kind {
        Kind::Mapped => {
            map_type == 1
                && matches!(bits, 8 | 16)
                && matches!(map_bits, 15 | 16 | 24 | 32)
                && map_len > 0
        }
        Kind::True => map_type <= 1 && matches!(bits, 15 | 16 | 24 | 32),
        Kind::Grey => map_type <= 1 && matches!(bits, 8 | 16),
    };
    if !valid || descriptor & 0xc0 != 0 {
        return Err(BAD);
    }
    let size = Size::new(u32::from(width), u32::from(height)).ok_or(BAD)?;
    Ok(Header {
        size,
        kind,
        rle,
        bits,
        map_first,
        map_len: if map_type == 1 { map_len } else { 0 },
        map_bits,
        alpha_bits: descriptor & 0x0f,
        right_to_left: descriptor & 0x10 != 0,
        top_down: descriptor & 0x20 != 0,
        map_at: 18usize.saturating_add(usize::from(id_len)),
    })
}

fn valid_header(head: &[u8]) -> bool {
    header(head).is_ok()
}

/// A 15/16-bit `ARRRRRGG GGGBBBBB` pixel as RGBA (the attribute bit as alpha when `alpha`).
fn rgb555(v: u16, alpha: bool) -> [u8; 4] {
    let five = |s: u16| {
        let c = (v >> s) & 0x1f;
        u8::try_from((c << 3) | (c >> 2)).unwrap_or(u8::MAX)
    };
    let a = if alpha && v & 0x8000 == 0 { 0 } else { 255 };
    [five(10), five(5), five(0), a]
}

/// A pixel of `bits` from `raw` (little-endian, BGR order) as RGBA.
fn colour(raw: &[u8], bits: u8, alpha_bits: u8) -> [u8; 4] {
    match (bits, raw) {
        (15 | 16, &[lo, hi]) => rgb555(u16::from_le_bytes([lo, hi]), bits == 16 && alpha_bits == 1),
        (24, &[b, g, r]) => [r, g, b, 255],
        (32, &[b, g, r, a]) => [r, g, b, a],
        _ => [0, 0, 0, 255],
    }
}

fn bytes_per(bits: u8) -> usize {
    usize::from(bits).div_ceil(8)
}

impl Tga {
    fn decode_header(data: &[u8], head: &Header, meter: &mut Meter) -> Result<Raster, FormatError> {
        let (width, rows) = (
            usize::try_from(head.size.width()).map_err(|_e| BAD)?,
            usize::try_from(head.size.height()).map_err(|_e| BAD)?,
        );
        let mut reader = ByteReader::at(data, head.map_at)?;
        let entry = bytes_per(head.map_bits);
        let mut map = Vec::with_capacity(usize::from(head.map_len));
        for _ in 0..head.map_len {
            map.push(colour(reader.take(entry)?, head.map_bits, head.alpha_bits));
        }
        let per = bytes_per(head.bits);
        let total = width.checked_mul(rows).ok_or(BAD)?;
        let alpha = match head.kind {
            Kind::Mapped => head.map_bits == 32 || (head.map_bits == 16 && head.alpha_bits == 1),
            Kind::True => head.bits == 32 || (head.bits == 16 && head.alpha_bits == 1),
            Kind::Grey => head.bits == 16,
        };
        let channels = if alpha { Channels::Rgba } else { Channels::Rgb };
        let per_pixel = channels.count();
        // The data left must hold every pixel before a buffer is made for them.
        let rest = data.get(reader.position()..).unwrap_or_default();
        if head.rle {
            fits(rest, head.size, RLE_PIXELS_PER_BYTE)?;
        } else if total.checked_mul(per).is_none_or(|need| need > rest.len()) {
            return Err(FormatError::Truncated);
        }
        meter.charge(units(total, PIXEL_WORK).saturating_add(units(data.len(), BYTE_WORK)))?;
        let mut out = zeroed(total.checked_mul(per_pixel).ok_or(BAD)?, head.size)?;
        // Writes stored pixel number `i` (its raw bytes) to its place: straight from the file or
        // the run-length packets, with no expanded copy (M3 measurement: the copy cost 3 bytes
        // a pixel).
        let mut put = |i: usize, raw: &[u8]| -> Result<(), FormatError> {
            let (sx, sy) = (i.checked_rem(width).unwrap_or(0), i.checked_div(width).unwrap_or(0));
            // Stored bottom-up and left-to-right unless the descriptor says otherwise.
            let x =
                if head.right_to_left { width.saturating_sub(1).saturating_sub(sx) } else { sx };
            let y = if head.top_down { sy } else { rows.saturating_sub(1).saturating_sub(sy) };
            let px = match head.kind {
                Kind::Mapped => {
                    let index =
                        raw.iter().rev().fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
                    let slot = index.checked_sub(usize::from(head.map_first)).ok_or(BAD)?;
                    *map.get(slot)
                        .ok_or(FormatError::Corrupt("a TGA colour index outside the map"))?
                }
                Kind::True => colour(raw, head.bits, head.alpha_bits),
                Kind::Grey => match *raw {
                    [l] => [l, l, l, 255],
                    [l, a] => [l, l, l, a],
                    _ => return Err(BAD),
                },
            };
            let at = y
                .checked_mul(width)
                .and_then(|row| row.checked_add(x))
                .and_then(|p| p.checked_mul(per_pixel))
                .ok_or(BAD)?;
            out.get_mut(at..at.saturating_add(per_pixel))
                .ok_or(BAD)?
                .copy_from_slice(px.get(..per_pixel).unwrap_or(&px));
            Ok(())
        };
        if head.rle {
            let mut i = 0usize;
            while i < total {
                let packet = reader.u8()?;
                let count =
                    usize::from(packet & 0x7f).saturating_add(1).min(total.saturating_sub(i));
                if packet & 0x80 != 0 {
                    let px = reader.take(per)?;
                    for k in 0..count {
                        put(i.saturating_add(k), px)?;
                    }
                } else {
                    let run = reader.take(count.checked_mul(per).ok_or(BAD)?)?;
                    for (k, px) in run.chunks_exact(per.max(1)).enumerate() {
                        put(i.saturating_add(k), px)?;
                    }
                }
                i = i.saturating_add(count);
            }
        } else {
            let all = reader.take(total.checked_mul(per).ok_or(BAD)?)?;
            for (i, px) in all.chunks_exact(per.max(1)).enumerate() {
                put(i, px)?;
            }
        }
        Raster::new(head.size, channels, out)
    }
}

/// Decodes a TGA file, its work charged to `meter` before it is done.
///
/// # Errors
/// [`FormatError`] for a malformed, truncated or too costly file.
pub fn decode_metered(
    data: &[u8],
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let h = header(data)?;
    limits.check(h.size)?;
    Tga::decode_header(data, &h, meter)
}

impl Format for Tga {
    fn name(&self) -> &'static str {
        "tga"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/x-tga", "image/x-targa"]
    }

    fn magic(&self) -> Magic {
        Magic::Extension(&["tga", "tpic", "icb", "vda", "vst"], valid_header)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let h = header(data)?;
        limits.check(h.size)?;
        Ok(ImageInfo { stored: h.size, orientation: Orientation::Identity, icc: None })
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
            return Err(FormatError::Corrupt("the TGA header changed between probe and decode"));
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
    use super::Tga;
    use cartouche_format::{Channels, Format, FormatError, Limits};

    /// A TGA header for `image_type`, `w`×`h`, `bits`, `descriptor`, and an optional colour map
    /// (`first`, entries of `map_bits`), then `body`.
    fn tga(
        image_type: u8,
        w: u16,
        h: u16,
        bits: u8,
        descriptor: u8,
        map: Option<(u16, u8, &[u8])>,
        body: &[u8],
    ) -> Vec<u8> {
        let mut v = vec![0, u8::from(map.is_some()), image_type];
        let (first, map_bits, entries) = map.unwrap_or((0, 0, &[]));
        let len =
            if map_bits == 0 { 0 } else { entries.len() as u16 / u16::from(map_bits.div_ceil(8)) };
        v.extend_from_slice(&first.to_le_bytes());
        v.extend_from_slice(&len.to_le_bytes());
        v.push(map_bits);
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&[bits, descriptor]);
        v.extend_from_slice(entries);
        v.extend_from_slice(body);
        v
    }

    fn decode(data: &[u8]) -> Result<(Channels, Vec<u8>), FormatError> {
        let info = Tga.probe(data, Limits::default())?;
        Tga.decode(data, &info, info.stored, Limits::default()).map(|r| (r.channels, r.pixels))
    }

    #[test]
    fn origins_turn_rows_and_columns() {
        // 2x2, 24-bit, stored order: A B / C D.
        let body = [1, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0];
        let reds = |d: u8| {
            decode(&tga(2, 2, 2, 24, d, None, &body))
                .unwrap()
                .1
                .chunks(3)
                .map(|p| p[2])
                .collect::<Vec<_>>()
        };
        assert_eq!(reds(0x00), [3, 4, 1, 2], "bottom-left origin");
        assert_eq!(reds(0x20), [1, 2, 3, 4], "top-left");
        assert_eq!(reds(0x10), [4, 3, 2, 1], "bottom-right");
        assert_eq!(reds(0x30), [2, 1, 4, 3], "top-right");
    }

    #[test]
    fn run_length_packets_may_cross_rows() {
        // 3x2 grey RLE, top-left: a run of 4 (value 9) then 2 raw (7, 8).
        let (_, px) = decode(&tga(11, 3, 2, 8, 0x20, None, &[0x83, 9, 0x01, 7, 8])).unwrap();
        assert_eq!(px.chunks(3).map(|p| p[0]).collect::<Vec<_>>(), [9, 9, 9, 9, 7, 8]);
    }

    #[test]
    fn colour_maps_and_alpha() {
        // Mapped, first index 1, 24-bit entries: index 1 = red, 2 = green.
        let map = [0, 0, 255, 0, 255, 0];
        let (_, px) = decode(&tga(1, 2, 1, 8, 0x20, Some((1, 24, &map)), &[2, 1])).unwrap();
        assert_eq!(px, [0, 255, 0, 255, 0, 0]);
        // An index below the map's first entry is an error.
        assert!(decode(&tga(1, 1, 1, 8, 0x20, Some((1, 24, &map)), &[0])).is_err());
        assert_eq!(
            decode(&tga(2, 1, 1, 32, 0x28, None, &[1, 2, 3, 4])).unwrap(),
            (Channels::Rgba, vec![3, 2, 1, 4])
        );
        // 16-bit with one alpha bit, the bit clear: transparent.
        assert_eq!(decode(&tga(2, 1, 1, 16, 0x21, None, &[0x1f, 0x00])).unwrap().1, [0, 0, 255, 0]);
    }

    #[test]
    fn the_header_must_be_consistent_or_the_file_is_not_a_tga() {
        let valid = |t: u8, bits: u8, map: Option<(u16, u8, &[u8])>, d: u8| {
            super::header(&tga(t, 1, 1, bits, d, map, &[])).is_ok()
        };
        let map: &[u8] = &[0, 0, 0];
        assert!(valid(1, 8, Some((0, 24, map)), 0), "mapped with a map");
        assert!(!valid(1, 8, None, 0), "mapped without a map");
        assert!(!valid(1, 24, Some((0, 24, map)), 0), "mapped with 24-bit indices");
        assert!(!valid(1, 8, Some((0, 8, &[0])), 0), "an 8-bit colour map");
        assert!(valid(2, 24, None, 0) && valid(2, 15, None, 0) && valid(2, 32, None, 0));
        assert!(!valid(2, 8, None, 0), "true colour at 8 bits");
        assert!(valid(3, 8, None, 0) && valid(3, 16, None, 0));
        assert!(!valid(3, 24, None, 0), "grey at 24 bits");
        assert!(!valid(2, 24, None, 0x40), "reserved descriptor bits");
        assert!(!valid(4, 24, None, 0), "an unknown image type");
        assert!(
            valid(9, 8, Some((0, 24, map)), 0) && valid(10, 24, None, 0) && valid(11, 8, None, 0)
        );
    }

    #[test]
    fn fifteen_and_sixteen_bit_pixels_expand_each_channel_exactly() {
        // 0b0_10000_01000_00100: red 16, green 8, blue 4 of 31 -> (16<<3)|(16>>2) etc.
        let px = 0b0100_0001_0000_0100u16.to_le_bytes();
        let (_, rgb) = decode(&tga(2, 1, 1, 15, 0x20, None, &px)).unwrap();
        assert_eq!(rgb, [132, 66, 33]);
        // 16 bits with one alpha bit, the bit set: opaque.
        let set = (0x8000u16 | 0x001f).to_le_bytes();
        assert_eq!(decode(&tga(2, 1, 1, 16, 0x21, None, &set)).unwrap().1, [0, 0, 255, 255]);
        // 16 bits without an alpha bit in the descriptor: opaque RGB whatever the top bit.
        assert_eq!(
            decode(&tga(2, 1, 1, 16, 0x20, None, &[0x1f, 0x00])).unwrap(),
            (Channels::Rgb, vec![0, 0, 255])
        );
    }

    #[test]
    fn sixteen_bit_indices_grey_alpha_and_mapped_rle() {
        // Mapped with 16-bit indices, first entry 300: index 301 is green.
        let map = [0, 0, 255, 0, 255, 0];
        let (_, px) =
            decode(&tga(1, 1, 1, 16, 0x20, Some((300, 24, &map)), &301u16.to_le_bytes())).unwrap();
        assert_eq!(px, [0, 255, 0]);
        // Grey with alpha.
        assert_eq!(
            decode(&tga(3, 1, 1, 16, 0x28, None, &[100, 50])).unwrap(),
            (Channels::Rgba, vec![100, 100, 100, 50])
        );
        // Mapped RLE: a run of 3 of index 1.
        let (_, px) = decode(&tga(9, 3, 1, 8, 0x20, Some((0, 24, &map)), &[0x82, 1])).unwrap();
        assert_eq!(px, [0, 255, 0, 0, 255, 0, 0, 255, 0]);
    }

    #[test]
    fn only_a_tga_extension_and_a_valid_header_are_accepted() {
        let file = tga(2, 1, 1, 24, 0, None, &[0, 0, 0]);
        assert!(!Tga.magic().matches(&file), "never by content alone");
        assert!(Tga.magic().matches_named(&file, Some("tga")));
        assert!(!Tga.magic().matches_named(&file, Some("png")));
        assert!(!Tga.magic().matches_named(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", Some("tga")));
        assert_eq!(decode(&tga(2, 4, 4, 24, 0, None, &[0; 5])), Err(FormatError::Truncated));
        assert!(decode(&tga(2, 0, 4, 24, 0, None, &[])).is_err());
    }
}
