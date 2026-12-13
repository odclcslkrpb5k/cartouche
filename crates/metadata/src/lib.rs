//! Metadata parsed once, for every container (docs/plan.md §5): each format crate finds the raw
//! EXIF or XMP blob in its own container and hands it here.
//!
//! The blobs are outside data, so this crate carries the no-panic lint block (docs/plan.md §7).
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

use cartouche_format::Orientation;

/// The EXIF orientation tag (0x0112) in IFD0.
const ORIENTATION_TAG: u16 = 0x0112;

/// A bounds-checked reader of a TIFF structure in either byte order.
struct Tiff<'a> {
    data: &'a [u8],
    little: bool,
}

impl Tiff<'_> {
    fn u16_at(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }

    fn u32_at(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }
}

/// The orientation an EXIF blob records, if it records a valid one. `blob` starts at the TIFF
/// header ("II*\0" or "MM\0*"); a leading "Exif\0\0", as JPEG's APP1 carries it, is skipped.
#[must_use]
pub fn exif_orientation(blob: &[u8]) -> Option<Orientation> {
    let data = blob.strip_prefix(b"Exif\0\0").unwrap_or(blob);
    let little = match data.get(0..4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let tiff = Tiff { data, little };
    let ifd0 = usize::try_from(tiff.u32_at(4)?).ok()?;
    let entries = tiff.u16_at(ifd0)?;
    let first = ifd0.checked_add(2)?;
    (0..usize::from(entries)).find_map(|i| {
        let entry = first.checked_add(i.checked_mul(12)?)?;
        if tiff.u16_at(entry)? != ORIENTATION_TAG {
            return None;
        }
        // Type SHORT (3), count 1: the value sits in the first two bytes of the value field.
        if tiff.u16_at(entry.checked_add(2)?)? != 3 {
            return None;
        }
        Orientation::from_exif(tiff.u16_at(entry.checked_add(8)?)?)
    })
}

/// The orientation an XMP packet records (`tiff:Orientation`), as an attribute or an element.
/// The fallback when there is no EXIF orientation (docs/plan.md §5).
#[must_use]
pub fn xmp_orientation(packet: &[u8]) -> Option<Orientation> {
    let text = std::str::from_utf8(packet).ok()?;
    let (_, after) = text.split_once("tiff:Orientation")?;
    let digits: String = after
        .trim_start_matches(|c: char| {
            c == '=' || c == '"' || c == '\'' || c == '>' || c.is_whitespace()
        })
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Orientation::from_exif(digits.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::{exif_orientation, xmp_orientation};
    use cartouche_format::Orientation;

    /// A minimal TIFF with one IFD0 entry: the orientation tag, SHORT, count 1, `value`.
    fn tiff(little: bool, value: u16) -> Vec<u8> {
        let w16 = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let w32 = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut t = Vec::new();
        t.extend_from_slice(if little { b"II" } else { b"MM" });
        t.extend_from_slice(&w16(42));
        t.extend_from_slice(&w32(8));
        t.extend_from_slice(&w16(1));
        t.extend_from_slice(&w16(0x0112));
        t.extend_from_slice(&w16(3));
        t.extend_from_slice(&w32(1));
        t.extend_from_slice(&w16(value));
        t.extend_from_slice(&[0, 0]);
        t.extend_from_slice(&w32(0));
        t
    }

    #[test]
    fn both_byte_orders_and_the_jpeg_prefix() {
        assert_eq!(exif_orientation(&tiff(true, 6)), Some(Orientation::Rotate90));
        assert_eq!(exif_orientation(&tiff(false, 8)), Some(Orientation::Rotate270));
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff(true, 3));
        assert_eq!(exif_orientation(&app1), Some(Orientation::Rotate180));
    }

    #[test]
    fn invalid_values_and_shapes_give_none() {
        assert_eq!(exif_orientation(&tiff(true, 9)), None);
        assert_eq!(exif_orientation(&tiff(true, 0)), None);
        assert_eq!(exif_orientation(b"II*\0\xff\xff\xff\xff"), None);
        assert_eq!(exif_orientation(b"not tiff"), None);
        assert_eq!(exif_orientation(&[]), None);
        // Cut into the value itself (value 2 bytes, padding 2, next-IFD offset 4).
        let mut t = tiff(true, 6);
        t.truncate(t.len() - 8);
        assert_eq!(exif_orientation(&t), None);
    }

    #[test]
    fn xmp_attribute_and_element_forms() {
        assert_eq!(xmp_orientation(br#"<rdf tiff:Orientation="6"/>"#), Some(Orientation::Rotate90));
        assert_eq!(
            xmp_orientation(b"<tiff:Orientation>8</tiff:Orientation>"),
            Some(Orientation::Rotate270)
        );
        assert_eq!(xmp_orientation(br#"tiff:Orientation="12""#), None);
        assert_eq!(xmp_orientation(b"nothing here"), None);
    }
}
