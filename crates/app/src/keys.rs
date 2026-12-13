//! What each key means (docs/plan.md §4.5). Keys are bound by keysym, so they work on any
//! layout; the display reports the keysym with Shift and Lock applied.

use cartouche_format::Orientation;

/// What a key asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// `q`, `w`, Ctrl+Q, Ctrl+W: close at once (owner, 2026-12-12).
    Close,
    /// `m`, `v`, `r`, `R`: a new view transform (owner, 2026-12-12).
    View(ViewKey),
    /// F11 (and a double click): fullscreen on or off (docs/plan.md §4.5).
    ToggleFullscreen,
    /// Escape: leave fullscreen; it never closes the window.
    LeaveFullscreen,
}

/// The view keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewKey {
    FlipHorizontal,
    FlipVertical,
    RotateClockwise,
    RotateCounterClockwise,
}

impl ViewKey {
    /// `view` after this key.
    pub(crate) fn apply(self, view: Orientation) -> Orientation {
        match self {
            Self::FlipHorizontal => view.flip_horizontal(),
            Self::FlipVertical => view.flip_vertical(),
            Self::RotateClockwise => view.rotate_cw(),
            Self::RotateCounterClockwise => view.rotate_ccw(),
        }
    }
}

/// The action for `keysym` (with Shift applied), with or without Ctrl; `None` for any other
/// key. Ctrl+V is not a flip: it is reserved for paste (M8).
pub(crate) fn action(keysym: u32, ctrl: bool) -> Option<Action> {
    match (keysym, ctrl) {
        (0x71 | 0x77 | 0x51 | 0x57, _) => Some(Action::Close),
        (0x6d, false) => Some(Action::View(ViewKey::FlipHorizontal)),
        (0x76, false) => Some(Action::View(ViewKey::FlipVertical)),
        (0x72, false) => Some(Action::View(ViewKey::RotateClockwise)),
        (0x52, false) => Some(Action::View(ViewKey::RotateCounterClockwise)),
        (0xffc8, _) => Some(Action::ToggleFullscreen),
        (0xff1b, _) => Some(Action::LeaveFullscreen),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, action};
    use cartouche_format::Orientation;

    fn view(keysym: u32) -> Option<Orientation> {
        match action(keysym, false) {
            Some(Action::View(key)) => Some(key.apply(Orientation::Identity)),
            _ => None,
        }
    }

    #[test]
    fn close_keys_with_or_without_ctrl() {
        for k in [0x71, 0x77, 0x51, 0x57] {
            assert_eq!(action(k, false), Some(Action::Close));
            assert_eq!(action(k, true), Some(Action::Close));
        }
    }

    #[test]
    fn view_keys_and_their_transforms() {
        assert_eq!(view(0x6d), Some(Orientation::FlipHorizontal), "m");
        assert_eq!(view(0x76), Some(Orientation::FlipVertical), "v");
        assert_eq!(view(0x72), Some(Orientation::Rotate90), "r");
        assert_eq!(view(0x52), Some(Orientation::Rotate270), "R");
        assert_eq!(action(0x76, true), None, "Ctrl+V is paste, not a flip");
        assert_eq!(action(0x61, false), None);
        assert_eq!(action(0xffc8, false), Some(Action::ToggleFullscreen), "F11");
        assert_eq!(action(0xff1b, false), Some(Action::LeaveFullscreen), "Escape never closes");
    }
}
