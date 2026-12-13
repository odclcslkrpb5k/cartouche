//! The window title, which carries all of Cartouche's state (docs/plan.md §4.6).

use cartouche_format::{Orientation, Size};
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

/// The view transform in words, for the title (docs/plan.md §4.5): `rotated 90°`, `flipped H`,
/// `flipped V, rotated 90°`; `None` for none. A flip is applied first, then the turn; of the two
/// ways to say a flipped view, the one with the smaller turn is used.
pub(crate) fn view(view: Orientation) -> Option<String> {
    use Orientation::{FlipHorizontal, FlipVertical, Identity, Rotate90, Rotate180, Rotate270};
    // Turns from the smallest (a quarter either way before a half); no flip before a flip.
    let turns = [
        (Identity, ""),
        (Rotate90, "rotated 90°"),
        (Rotate270, "rotated 270°"),
        (Rotate180, "rotated 180°"),
    ];
    let flips = [(Identity, ""), (FlipHorizontal, "flipped H"), (FlipVertical, "flipped V")];
    if view == Identity {
        return None;
    }
    turns.iter().find_map(|&(turn, degrees)| {
        flips.iter().find(|&&(flip, _)| flip.then(turn) == view).map(|&(_, flipped)| {
            [flipped, degrees].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(", ")
        })
    })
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
    fn every_view_transform_has_words_and_the_shortest_are_used() {
        use super::view;
        use cartouche_format::Orientation;
        assert_eq!(view(Orientation::Identity), None);
        assert_eq!(view(Orientation::Rotate90).as_deref(), Some("rotated 90°"));
        assert_eq!(view(Orientation::Rotate180).as_deref(), Some("rotated 180°"));
        assert_eq!(view(Orientation::FlipHorizontal).as_deref(), Some("flipped H"));
        assert_eq!(view(Orientation::FlipVertical).as_deref(), Some("flipped V"), "not H and 180°");
        for o in Orientation::ALL {
            let words = view(o);
            assert_eq!(words.is_none(), o == Orientation::Identity, "{o:?}");
        }
        // The flip comes first in the words, as it is applied first.
        let flipped_then_turned = Orientation::FlipHorizontal.then(Orientation::Rotate90);
        assert_eq!(view(flipped_then_turned).as_deref(), Some("flipped H, rotated 90°"));
    }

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
