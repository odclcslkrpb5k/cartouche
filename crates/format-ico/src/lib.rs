//! ICO and CUR (docs/plan.md §5): Windows icons and cursors. Our own directory reader; each
//! entry is a PNG (through `cartouche-format-png`) or a DIB with an AND mask (through
//! `cartouche-format-bmp`).
//!
//! An icon holds several images. `probe` reports the largest; `decode` picks the smallest that
//! covers the size hint on both axes, so a 256-pixel icon shown at 32 is decoded from its
//! 32-pixel entry (docs/plan.md §5, "Pages"). Reads outside data, so it carries the no-panic
//! lint block (docs/plan.md §7).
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
    ByteReader, Format, FormatError, ImageInfo, Limits, Magic, Meter, Orientation, Raster, Size,
    units,
};

#[derive(Debug)]
pub struct Ico;

// The answer for any file whose structure is wrong for an icon or cursor, where no more is worth saying.
const BAD: FormatError = FormatError::Corrupt("not a valid ICO or CUR");
// PNG's 8-byte signature (PNG specification 5.2): an icon entry that starts with it is a PNG, not a
// BMP without its file header.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
// Work per directory entry read, in Meter units (crates/formats/tests/meter.rs). An embedded PNG
// is charged by paranoid-png itself.
const ENTRY_WORK: u64 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    /// The image's own size, from its header; the directory's (where 0 means 256) only when
    /// the header cannot be read, in which case decoding it fails anyway.
    size: Size,
    bits: u16,
    offset: usize,
    len: usize,
}

/// The directory: `count` 16-byte entries after a 6-byte header of type 1 (icon) or 2 (cursor).
fn directory(data: &[u8], meter: &mut Meter) -> Result<Vec<Entry>, FormatError> {
    let mut r = ByteReader::new(data);
    let (reserved, kind, count) = (r.u16_le()?, r.u16_le()?, r.u16_le()?);
    if reserved != 0 || !matches!(kind, 1 | 2) || count == 0 {
        return Err(BAD);
    }
    meter.charge(units(usize::from(count), ENTRY_WORK))?;
    let mut entries = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let edge = |b: u8| if b == 0 { 256 } else { u32::from(b) };
        let (w, h) = (edge(r.u8()?), edge(r.u8()?));
        let _colours = r.u8()?;
        let _reserved = r.u8()?;
        let _planes_or_hotspot_x = r.u16_le()?;
        let bits = r.u16_le()?;
        let len = usize::try_from(r.u32_le()?).map_err(|_e| BAD)?;
        let offset = usize::try_from(r.u32_le()?).map_err(|_e| BAD)?;
        // The directory's size is a claim: an entry can decode larger than the largest it lists
        // (found by fuzzing), and the window is planned for the largest.
        let image = offset.checked_add(len).and_then(|end| data.get(offset..end));
        let size = image.and_then(own_size).or_else(|| Size::new(w, h)).ok_or(BAD)?;
        entries.push(Entry { size, bits, offset, len });
    }
    Ok(entries)
}

/// An entry's size from its own header: a PNG's IHDR (the first chunk, PNG specification 5.6),
/// or a DIB's.
fn own_size(image: &[u8]) -> Option<Size> {
    if image.starts_with(PNG) {
        let ihdr = image.get(12..24)?;
        let word = |at: usize| ihdr.get(at..at.saturating_add(4))?.try_into().ok();
        if ihdr.get(..4) != Some(b"IHDR") {
            return None;
        }
        return Size::new(u32::from_be_bytes(word(4)?), u32::from_be_bytes(word(8)?));
    }
    cartouche_format_bmp::dib_size(image)
}

/// The head of an icon or cursor: the header, and a first entry that points past the directory.
fn looks_like_ico(head: &[u8]) -> bool {
    let word = |at: usize| {
        head.get(at..at.saturating_add(2)).and_then(|b| b.try_into().ok()).map(u16::from_le_bytes)
    };
    let offset = head.get(18..22).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    let count = word(4).unwrap_or(0);
    word(0) == Some(0)
        && matches!(word(2), Some(1 | 2))
        && count > 0
        && head.get(9) == Some(&0)
        && offset
            .is_some_and(|o| u64::from(o) >= u64::from(count).saturating_mul(16).saturating_add(6))
}

/// The entry to decode for `hint`: the smallest covering it on both axes, the largest if none
/// does; more colour bits break ties.
fn choose(entries: &[Entry], hint: Option<Size>) -> Option<Entry> {
    let area = |e: &Entry| e.size.pixels();
    let largest = entries.iter().copied().max_by_key(|e| (area(e), e.bits));
    let Some(hint) = hint else { return largest };
    entries
        .iter()
        .copied()
        .filter(|e| e.size.width() >= hint.width() && e.size.height() >= hint.height())
        .min_by_key(|e| (area(e), u16::MAX.saturating_sub(e.bits)))
        .or(largest)
}

fn decode_entry(
    data: &[u8],
    entry: Entry,
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let end = entry.offset.checked_add(entry.len).ok_or(BAD)?;
    let image = data.get(entry.offset..end).ok_or(FormatError::Truncated)?;
    if image.starts_with(PNG) {
        cartouche_format_png::decode_metered(image, limits, meter)
    } else {
        cartouche_format_bmp::decode_dib(image, limits, meter)
    }
}

/// Decodes the entry of an icon or cursor that suits `hint` (the largest without one), its
/// work charged to `meter` before it is done.
///
/// # Errors
/// [`FormatError`] for a malformed, truncated or too costly file.
pub fn decode_metered(
    data: &[u8],
    hint: Option<Size>,
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let entries = directory(data, meter)?;
    let entry = choose(&entries, hint).ok_or(BAD)?;
    limits.check(entry.size)?;
    decode_entry(data, entry, limits, meter)
}

impl Format for Ico {
    fn name(&self) -> &'static str {
        "ico"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/vnd.microsoft.icon", "image/x-icon", "image/x-win-bitmap"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_ico)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        // The directory's sizes are claims: the largest entry is decoded once here, so the size
        // the window is planned for is the image's own (icons are small; this costs little).
        let raster = decode_metered(data, None, limits, &mut Meter::new(limits))?;
        Ok(ImageInfo { stored: raster.size, orientation: Orientation::Identity, icc: None })
    }

    fn decode(
        &self,
        data: &[u8],
        _info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        decode_metered(data, Some(hint), limits, &mut Meter::new(limits))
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
    use super::{Entry, Ico, choose};
    use cartouche_format::{Format, Limits, Size};

    /// An icon whose directory lists each `(claimed side, real side)`: a 32-bit DIB of the real
    /// side, its AND mask clear.
    fn icon(entries: &[(u8, u32)]) -> Vec<u8> {
        let mut v = vec![0, 0, 1, 0, entries.len() as u8, 0];
        let mut images = Vec::new();
        let mut offset = 6 + 16 * entries.len();
        for &(claimed, side) in entries {
            let mut dib = Vec::new();
            for n in [40, side, side * 2] {
                dib.extend_from_slice(&n.to_le_bytes());
            }
            dib.extend_from_slice(&[1, 0, 32, 0]);
            dib.extend_from_slice(&[0; 24]);
            dib.extend(std::iter::repeat_n(255, (side * side * 4) as usize));
            dib.extend(std::iter::repeat_n(0, (side.div_ceil(32) * 4 * side) as usize));
            v.extend_from_slice(&[claimed, claimed, 0, 0, 1, 0, 32, 0]);
            v.extend_from_slice(&(dib.len() as u32).to_le_bytes());
            v.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += dib.len();
            images.extend(dib);
        }
        v.extend(images);
        v
    }

    #[test]
    fn a_png_entrys_size_is_its_ihdrs() {
        let png = include_bytes!("../../formats/tests/fixtures/png/rgb8.png");
        assert_eq!(super::own_size(png), Size::new(64, 48));
        let mut renamed = png.to_vec();
        renamed[12..16].copy_from_slice(b"IHDX");
        assert_eq!(super::own_size(&renamed), None, "no IHDR first: no size of its own");
        assert_eq!(super::own_size(&png[..20]), None, "cut short");
    }

    #[test]
    fn entries_are_chosen_by_their_own_size_not_the_directorys() {
        // The directory says 32 and 48; the images are 4 and 2. Chosen by the claims, the probe
        // would plan for 2x2 and a decode for 2x2 would give 4x4 (found by fuzzing).
        let data = icon(&[(32, 4), (48, 2)]);
        let info = Ico.probe(&data, Limits::default()).unwrap();
        assert_eq!(info.stored, Size::new(4, 4).unwrap());
        let at = |side| {
            let hint = Size::new(side, side).unwrap();
            Ico.decode(&data, &info, hint, Limits::default()).unwrap().size
        };
        assert_eq!(at(2), Size::new(2, 2).unwrap());
        assert_eq!(at(3), Size::new(4, 4).unwrap());
    }

    fn e(side: u32, bits: u16) -> Entry {
        Entry { size: Size::new(side, side).unwrap(), bits, offset: 0, len: 0 }
    }

    #[test]
    fn the_smallest_entry_covering_the_hint_wins_then_more_bits() {
        let entries = [e(16, 32), e(32, 8), e(32, 32), e(256, 32), e(48, 32)];
        let s = |n| Some(Size::new(n, n).unwrap());
        assert_eq!(choose(&entries, s(30)), Some(e(32, 32)));
        assert_eq!(choose(&entries, s(33)), Some(e(48, 32)));
        assert_eq!(choose(&entries, s(500)), Some(e(256, 32)), "the largest when none covers");
        assert_eq!(choose(&entries, None), Some(e(256, 32)));
        assert_eq!(choose(&[], None), None);
    }
}
