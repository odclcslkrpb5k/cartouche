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

const BAD: FormatError = FormatError::Corrupt("not a valid ICO or CUR");
// PNG's 8-byte signature (PNG specification 5.2): an icon entry that starts with it is a PNG, not a
// BMP without its file header.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
// Work per directory entry read, and per pixel of an embedded PNG (the png crate meters nothing
// itself), in Meter units (crates/formats/tests/meter.rs).
const ENTRY_WORK: u64 = 32;
const PNG_PIXEL_WORK: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    /// From the directory: 0 there means 256.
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
        let size = Size::new(w, h).ok_or(BAD)?;
        entries.push(Entry { size, bits, offset, len });
    }
    Ok(entries)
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
        let png = cartouche_format_png::Png;
        let info = png.probe(image, limits)?;
        let pixels = usize::try_from(info.stored.pixels()).unwrap_or(usize::MAX);
        meter.charge(units(pixels, PNG_PIXEL_WORK))?;
        png.decode(image, &info, info.stored, limits)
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
mod tests {
    use super::{Entry, choose};
    use cartouche_format::Size;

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
