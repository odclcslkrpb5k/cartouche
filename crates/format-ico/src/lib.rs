//! ICO and CUR (docs/plan.md §5): Windows icons and cursors, through paranoid-ico: our owner's own
//! decoder (plan §11, 2026-12-23), no `unsafe`, its work metered over all it reads.
//!
//! An icon holds several images. `probe` reports the largest that can be shown; `decode` picks the
//! smallest that covers the size hint on both axes, so a 256-pixel icon shown at 32 is decoded
//! from its 32-pixel entry (docs/plan.md §5, "Pages"). An entry damaged beyond showing gives way
//! to the next best.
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
    Format, FormatError, ImageInfo, Limits, Magic, Orientation, Raster, Size, TOO_MUCH_WORK,
};

#[derive(Debug)]
pub struct Ico;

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

/// Our limits, in paranoid-ico's terms, work included.
fn their_limits(limits: Limits) -> paranoid_ico::Limits {
    paranoid_ico::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_ico::Error) -> FormatError {
    match e {
        paranoid_ico::Error::Truncated => FormatError::Truncated,
        paranoid_ico::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_ico::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_ico::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_ico::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_ico::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The picture for a place of the size `wanted`, or the largest.
fn picture(data: &[u8], wanted: Option<Size>, limits: Limits) -> Result<Raster, FormatError> {
    let wanted = wanted.map(|size| (size.width(), size.height()));
    let image = paranoid_ico::decode(data, wanted, their_limits(limits)).map_err(error)?;
    let size = image.raster.size();
    let count = image.raster.channels().count();
    let raster =
        Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
    if image.complete { Ok(raster) } else { raster.cut_short() }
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
        // The directory's sizes are claims, and an entry may be past showing: the largest is decoded
        // once here, so the window is planned for a picture there is (icons are small).
        let raster = picture(data, None, limits)?;
        limits.check(raster.size)?;
        Ok(ImageInfo { stored: raster.size, orientation: Orientation::Identity, icc: None })
    }

    fn decode(
        &self,
        data: &[u8],
        _info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        picture(data, Some(hint), limits)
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
    use super::Ico;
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

    #[test]
    fn a_picture_past_showing_gives_way_to_the_next() {
        // The larger entry is cut off inside its header: the smaller is whole, and the probe plans for it.
        let data = icon(&[(2, 2), (8, 8)]);
        let second = 6 + 16 * 2 + 40 + 2 * 2 * 4 + 2 * 4;
        let shown = |len: usize| Ico.probe(&data[..len], Limits::default()).unwrap().stored;
        assert_eq!(shown(second + 8), Size::new(2, 2).unwrap());
        // Its header there but not one pixel: blank, it would have been refused, and the icon with it.
        assert_eq!(shown(second + 40), Size::new(2, 2).unwrap());
        assert_eq!(shown(data.len()), Size::new(8, 8).unwrap());
    }
}
