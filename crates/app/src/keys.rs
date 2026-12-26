//! What each key means (docs/plan.md §4.5). Keys are bound by keysym, so they work on any
//! layout; the display reports the keysym with Shift and Lock applied.

use crate::folder::Step;
use cartouche_format::Orientation;

/// What a key asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// `q`, `w`, Ctrl+Q, Ctrl+W: close at once (owner, 2026-12-12).
    Close,
    /// `m`, `v`, `r`, `R`: a new view transform (owner, 2026-12-12).
    View(ViewKey),
    /// `f` (owner, 2026-12-26), F11 (and a double click): fullscreen on or off (docs/plan.md §4.5).
    ToggleFullscreen,
    /// Escape: leave fullscreen; it never closes the window.
    LeaveFullscreen,
    /// `0`, `F`, keypad 0: fit the window (docs/plan.md §4.5).
    Fit,
    /// `1`, keypad 1: actual size, about the pointer.
    ActualSize,
    /// `+` (or `=`, its unshifted key), keypad plus: one step in, about the pointer.
    ZoomIn,
    /// `-`, keypad minus: one step out.
    ZoomOut,
    /// The arrows, when zoomed: pan by an eighth of the window (dx, dy in eighths).
    Pan(i8, i8),
    /// `t`: tiling on or off (docs/plan.md §4.5).
    ToggleTile,
    /// Ctrl+C: copy the image, as shown, at full resolution (docs/plan.md §4.8).
    Copy,
    /// Ctrl+V: show the clipboard's image (docs/plan.md §4.8).
    Paste,
    /// Space: pause or play an animation (docs/plan.md §4.5).
    TogglePause,
    /// `.` and `,` by keysym: one frame forwards or backwards, pausing.
    StepFrame { forward: bool },
    /// Page Down/Up, Home, End: the next, previous, first or last image (Right and Left are
    /// [`Action::Pan`] keys that navigate when not zoomed).
    Navigate(Step),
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
        (0xffc8, _) | (0x66, false) => Some(Action::ToggleFullscreen),
        (0x30 | 0x46 | 0xffb0 | 0xff9e, false) => Some(Action::Fit),
        (0x74, false) => Some(Action::ToggleTile),
        (0x20, false) => Some(Action::TogglePause),
        (0x63, true) => Some(Action::Copy),
        (0x76, true) => Some(Action::Paste),
        (0x2e, false) => Some(Action::StepFrame { forward: true }),
        (0x2c, false) => Some(Action::StepFrame { forward: false }),
        (0xff56, false) => Some(Action::Navigate(Step::Next)),
        (0xff55, false) => Some(Action::Navigate(Step::Previous)),
        (0xff50, false) => Some(Action::Navigate(Step::First)),
        (0xff57, false) => Some(Action::Navigate(Step::Last)),
        (0x31 | 0xffb1 | 0xff9c, false) => Some(Action::ActualSize),
        (0x2b | 0x3d | 0xffab, false) => Some(Action::ZoomIn),
        (0x2d | 0xffad, false) => Some(Action::ZoomOut),
        (0xff51, false) => Some(Action::Pan(1, 0)),
        (0xff53, false) => Some(Action::Pan(-1, 0)),
        (0xff52, false) => Some(Action::Pan(0, 1)),
        (0xff54, false) => Some(Action::Pan(0, -1)),
        (0xff1b, _) => Some(Action::LeaveFullscreen),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, action};
    use crate::folder::Step;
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
        assert_eq!(action(0x76, true), Some(Action::Paste), "Ctrl+V is paste, not a flip");
        assert_eq!(action(0x61, false), None);
        assert_eq!(action(0xffc8, false), Some(Action::ToggleFullscreen), "F11");
        assert_eq!(action(0x66, false), Some(Action::ToggleFullscreen), "f");
        assert_eq!(action(0x66, true), None, "Ctrl+F is not f");
        assert_eq!(action(0xff1b, false), Some(Action::LeaveFullscreen), "Escape never closes");
        assert_eq!(action(0x30, false), Some(Action::Fit), "0");
        assert_eq!(action(0x74, false), Some(Action::ToggleTile), "t");
        assert_eq!(action(0x74, true), None, "Ctrl+T is not t");
        assert_eq!(action(0x20, false), Some(Action::TogglePause), "Space");
        assert_eq!(action(0x63, true), Some(Action::Copy), "Ctrl+C");
        assert_eq!(action(0x63, false), None, "c alone is nothing");
        assert_eq!(action(0x76, true), Some(Action::Paste), "Ctrl+V");
        assert_eq!(action(0x2e, false), Some(Action::StepFrame { forward: true }), "period");
        assert_eq!(action(0x2c, false), Some(Action::StepFrame { forward: false }), "comma");
        assert_eq!(action(0xff56, false), Some(Action::Navigate(Step::Next)), "Page Down");
        assert_eq!(action(0xff55, false), Some(Action::Navigate(Step::Previous)), "Page Up");
        assert_eq!(action(0xff50, false), Some(Action::Navigate(Step::First)), "Home");
        assert_eq!(action(0xff57, false), Some(Action::Navigate(Step::Last)), "End");
        assert_eq!(action(0x46, false), Some(Action::Fit), "F");
        assert_eq!(action(0x31, false), Some(Action::ActualSize), "1");
        assert_eq!(action(0x2b, false), Some(Action::ZoomIn), "+");
        assert_eq!(action(0x2d, false), Some(Action::ZoomOut), "-");
        assert_eq!(action(0xff51, false), Some(Action::Pan(1, 0)), "Left shows more of the left");
    }
}
