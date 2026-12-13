//! The window title, which carries all of Cartouche's state (docs/plan.md §4.6).

use cartouche_format::Size;
use std::ffi::OsStr;

/// The file's name as text, with control characters and bidirectional overrides replaced, so a
/// name cannot spoof the title (U+202E would reverse the rest of it).
pub(crate) fn display_name(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|c| {
            let bidi = matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
            if c.is_control() || bidi { '?' } else { c }
        })
        .collect()
}

/// `name — 4032×3024 — 37%`: the image's own size and the zoom it is shown at.
pub(crate) fn for_image(name: &str, image: Size, shown: Size) -> String {
    let percent = u64::from(shown.width())
        .saturating_mul(100)
        .saturating_add(u64::from(image.width()) / 2)
        .checked_div(u64::from(image.width()))
        .unwrap_or(100);
    format!("{name} — {}×{} — {percent}%", image.width(), image.height())
}

/// `name — can't open: reason`.
pub(crate) fn for_error(name: &str, reason: &str) -> String {
    format!("{name} — can't open: {reason}")
}

#[cfg(test)]
mod tests {
    use super::{display_name, for_error, for_image};
    use cartouche_format::Size;
    use std::ffi::OsStr;

    #[test]
    fn names_cannot_spoof_the_title() {
        assert_eq!(display_name(OsStr::new("evil\u{202e}gpj.exe")), "evil?gpj.exe");
        assert_eq!(display_name(OsStr::new("tab\there")), "tab?here");
        assert_eq!(display_name(OsStr::new("café.jpg")), "café.jpg");
    }

    #[test]
    fn image_and_error_titles() {
        let image = Size::new(4032, 3024).unwrap();
        assert_eq!(
            for_image("a.jpg", image, Size::new(1344, 1008).unwrap()),
            "a.jpg — 4032×3024 — 33%"
        );
        assert_eq!(
            for_image("b.png", Size::new(640, 480).unwrap(), Size::new(640, 480).unwrap()),
            "b.png — 640×480 — 100%"
        );
        assert_eq!(
            for_error("c.jpg", "the file is truncated"),
            "c.jpg — can't open: the file is truncated"
        );
    }
}
