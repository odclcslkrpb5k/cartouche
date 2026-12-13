//! The window title, which carries all of Cartouche's state (docs/plan.md §4.6).

use cartouche_format::Size;
use std::ffi::OsStr;

/// The file's name as text, with control characters and bidirectional overrides replaced, so a
/// name cannot spoof the title (U+202E would reverse the rest of it).
pub(crate) fn display_name(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() || invisible(c) { '?' } else { c })
        .collect()
}

/// Characters that draw nothing yet change or hide what follows: bidirectional marks and
/// overrides, line and paragraph separators, and the zero-width and other format characters
/// (Unicode Cf) that `char::is_control` (Cc only) misses (M2 review). The list is Cf's
/// assigned ranges outside scripts' own joiners, which are kept: they shape real names.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}'
        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0001}' | '\u{e0020}'..='\u{e007f}')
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
        // Format characters and separators that is_control misses (M2 review).
        assert_eq!(display_name(OsStr::new("a\u{2028}b\u{200b}c\u{feff}.jpg")), "a?b?c?.jpg");
        assert_eq!(display_name(OsStr::new("x\u{e0041}y")), "x?y");
        // Joiners shape real names and stay.
        assert_eq!(display_name(OsStr::new("می\u{200c}خواهم")), "می\u{200c}خواهم");
    }

    #[test]
    fn image_and_error_titles() {
        let image = Size::new(4032, 3024).unwrap();
        // 335 of 1000 is 33.5%: rounded to the nearest, up.
        let k = Size::new(1000, 10).unwrap();
        assert_eq!(for_image("k", k, Size::new(335, 3).unwrap()), "k — 1000×10 — 34%");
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
