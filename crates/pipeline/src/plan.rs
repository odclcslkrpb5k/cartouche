//! Window and image sizes (docs/plan.md §4.1). Integer arithmetic only: no float rounding to
//! disagree between the planner, the decoder's scale choice and the resampler.

use cartouche_format::{Orientation, Size};

/// The smallest client size the window may have, per axis; `None` means no floor on that axis.
/// From the configuration file (docs/plan.md §4.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MinSize {
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl Default for MinSize {
    /// 128×128: room for the window manager's buttons and some of the title (owner, 2026-12-12).
    fn default() -> Self {
        Self { width: Some(128), height: Some(128) }
    }
}

/// The window's client size, and the size of the image centred inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub window: Size,
    pub image: Size,
}

/// `image` (already in displayed axes) scaled to fit inside `bound`, keeping its aspect ratio to
/// within half a pixel. Never upscales: an image that fits is returned as it is.
#[must_use]
pub fn fit(image: Size, bound: Size) -> Size {
    let (w, h) = (u128::from(image.width()), u128::from(image.height()));
    let (bw, bh) = (u128::from(bound.width()), u128::from(bound.height()));
    if w <= bw && h <= bh {
        return image;
    }
    // Compare the two scale factors bw/w and bh/h without dividing: w*bh against h*bw. Neither
    // product can overflow a u128 (both factors are u32), so saturation never happens; it is
    // spelled out only for the no-panic lints.
    let width_bound = w.saturating_mul(bh) >= h.saturating_mul(bw);
    let (fixed, other, num, den, other_bound) =
        if width_bound { (bound.width(), h, bw, w, bh) } else { (bound.height(), w, bh, h, bw) };
    // round(other * num / den) = (2 * other * num + den) / (2 * den).
    let scaled = other
        .saturating_mul(num)
        .saturating_mul(2)
        .saturating_add(den)
        .checked_div(den.saturating_mul(2))
        .unwrap_or(other_bound)
        .clamp(1, other_bound);
    let scaled = u32::try_from(scaled).unwrap_or(fixed);
    let result = if width_bound { Size::new(fixed, scaled) } else { Size::new(scaled, fixed) };
    result.unwrap_or(bound)
}

/// The window and image for `display` (the image in displayed axes) on a screen region `area`,
/// with the window at least `min` where `area` allows.
#[must_use]
pub fn plan(display: Size, area: Size, min: MinSize) -> Plan {
    let image = fit(display, area);
    let side = |shown: u32, floor: Option<u32>, room: u32| shown.max(floor.unwrap_or(0)).min(room);
    let window = Size::new(
        side(image.width(), min.width, area.width()),
        side(image.height(), min.height, area.height()),
    )
    .unwrap_or(image);
    Plan { window, image }
}

/// The size to decode a raster stored with `orientation` at, so that it shows at `target`: the
/// decoder's size hint is in stored axes (docs/plan.md §4.3), or orientations 5-8 would scale the
/// wrong side.
#[must_use]
pub fn stored_target(target: Size, orientation: Orientation) -> Size {
    if orientation.swaps_axes() { target.transposed() } else { target }
}

#[cfg(test)]
mod tests {
    use super::{MinSize, fit, plan, stored_target};
    use cartouche_format::{Orientation, Size};

    fn s(w: u32, h: u32) -> Size {
        Size::new(w, h).unwrap()
    }

    #[test]
    fn fit_matches_the_spike_cases() {
        // M0's planner on this host: work area 1916x1008 after xfwm4's frame.
        let area = s(1916, 1008);
        assert_eq!(fit(s(4000, 3000), area), s(1344, 1008));
        assert_eq!(fit(s(6000, 4000), area), s(1512, 1008));
        assert_eq!(fit(s(3278, 5120), area), s(645, 1008));
        assert_eq!(fit(s(1920, 1080), area), s(1792, 1008));
    }

    #[test]
    fn fit_never_upscales() {
        assert_eq!(fit(s(2, 2), s(1916, 1008)), s(2, 2));
        assert_eq!(fit(s(1916, 1008), s(1916, 1008)), s(1916, 1008));
    }

    #[test]
    fn extreme_aspect_ratios_keep_one_pixel() {
        assert_eq!(fit(s(100_000, 1), s(1000, 1000)), s(1000, 1));
        assert_eq!(fit(s(1, 100_000), s(1000, 1000)), s(1, 1000));
    }

    #[test]
    fn a_tiny_image_gets_the_minimum_window_and_stays_centred_at_its_size() {
        let p = plan(s(2, 2), s(1916, 1008), MinSize::default());
        assert_eq!(p.window, s(128, 128));
        assert_eq!(p.image, s(2, 2));
    }

    #[test]
    fn a_blank_floor_means_no_floor_on_that_axis() {
        let min = MinSize { width: Some(100), height: None };
        let p = plan(s(2, 2), s(1916, 1008), min);
        assert_eq!(p.window, s(100, 2));
    }

    #[test]
    fn the_floor_never_exceeds_the_screen() {
        let p = plan(s(2, 2), s(100, 80), MinSize::default());
        assert_eq!(p.window, s(100, 80));
    }

    #[test]
    fn stored_target_swaps_for_quarter_turns() {
        assert_eq!(stored_target(s(1344, 1008), Orientation::Rotate90), s(1008, 1344));
        assert_eq!(stored_target(s(1344, 1008), Orientation::FlipVertical), s(1344, 1008));
    }
}
