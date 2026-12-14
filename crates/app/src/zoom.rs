//! Zoom and pan (docs/plan.md §4.5), as plain arithmetic: where the image sits in the window for
//! a zoom level and a point of interest. No X, no rendering, so it is tested on its own.

use cartouche_format::Size;
use cartouche_pipeline::{Plan, Viewport, fit};

/// The largest zoom: 32 screen pixels to an image pixel.
const MAX_SCALE: f64 = 32.0;

/// One zoom step for `+`, `-` and the wheel.
pub(crate) const STEP: f64 = 1.25;

/// The zoom state: `None` is fitted to the window (never upscaled); `Some` is a scale relative to
/// the image's full resolution as displayed (1.0 is actual size) and the image point, in
/// full-resolution displayed coordinates, at the window's centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Zoom {
    pub(crate) scale: f64,
    pub(crate) centre: (f64, f64),
}

/// The scale at which `displayed` fits `window` (never above 1, as fit never upscales).
pub(crate) fn fit_scale(displayed: Size, window: Size) -> f64 {
    let sx = f64::from(window.width()) / f64::from(displayed.width());
    let sy = f64::from(window.height()) / f64::from(displayed.height());
    sx.min(sy).min(1.0)
}

/// `value` rounded to a pixel count of at least 1.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 1..=u32::MAX first"
)]
fn pixels(value: f64) -> u32 {
    value.round().clamp(1.0, f64::from(u32::MAX)) as u32
}

/// `value` rounded to a window coordinate.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "clamped to the i32 range first"
)]
fn coordinate(value: f64) -> i64 {
    i64::from(value.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32)
}

/// A window coordinate as a float: exact, as `coordinate` keeps them in the i32 range (so the
/// fallback is never taken).
fn real(value: i64) -> f64 {
    f64::from(i32::try_from(value).unwrap_or(0))
}

impl Zoom {
    /// The image's displayed size at this zoom, and its top-left in `window`: centred on an
    /// axis where it is smaller than the window; otherwise placed so `centre` is mid-window,
    /// clamped so no gap shows at either edge.
    pub(crate) fn viewport(&self, displayed: Size, window: Size) -> Viewport {
        let w = pixels(f64::from(displayed.width()) * self.scale);
        let h = pixels(f64::from(displayed.height()) * self.scale);
        let place = |image: u32, window: u32, centre: f64| {
            if image <= window {
                i64::from((window - image) / 2)
            } else {
                let wanted = f64::from(window) / 2.0 - centre * self.scale;
                coordinate(wanted).clamp(i64::from(window) - i64::from(image), 0)
            }
        };
        let origin =
            (place(w, window.width(), self.centre.0), place(h, window.height(), self.centre.1));
        Viewport { image: Size::new(w, h).unwrap_or(displayed), origin }
    }

    /// This zoom with its centre moved to what `viewport` actually shows (after clamping).
    fn settled(self, displayed: Size, window: Size) -> Self {
        let v = self.viewport(displayed, window);
        let centre_of =
            |window: u32, origin: i64| (f64::from(window) / 2.0 - real(origin)) / self.scale;
        let centre =
            (centre_of(window.width(), v.origin.0), centre_of(window.height(), v.origin.1));
        Self { centre, ..self }
    }

    /// The zoom at `scale` (clamped between fitting and [`MAX_SCALE`]) keeping the image point
    /// under window point `at` where it is; `None` when that is the fitted view.
    pub(crate) fn about(
        current: Option<Self>,
        scale: f64,
        at: (f64, f64),
        displayed: Size,
        window: Size,
    ) -> Option<Self> {
        let fitted = fit_scale(displayed, window);
        let from = current.unwrap_or_else(|| Self::fitted(displayed, window));
        let scale = scale.clamp(fitted, MAX_SCALE);
        if scale <= fitted {
            return None;
        }
        let v = from.viewport(displayed, window);
        let point =
            ((at.0 - real(v.origin.0)) / from.scale, (at.1 - real(v.origin.1)) / from.scale);
        let centre = (
            point.0 + (f64::from(window.width()) / 2.0 - at.0) / scale,
            point.1 + (f64::from(window.height()) / 2.0 - at.1) / scale,
        );
        Some(Self { scale, centre }.settled(displayed, window))
    }

    /// The fitted view as a zoom: its scale, centred on the image.
    pub(crate) fn fitted(displayed: Size, window: Size) -> Self {
        let centre = (f64::from(displayed.width()) / 2.0, f64::from(displayed.height()) / 2.0);
        Self { scale: fit_scale(displayed, window), centre }
    }

    /// This zoom panned by (`dx`, `dy`) screen pixels (positive moves the image right, down).
    pub(crate) fn panned(self, dx: f64, dy: f64, displayed: Size, window: Size) -> Self {
        let centre = (self.centre.0 - dx / self.scale, self.centre.1 - dy / self.scale);
        Self { centre, ..self }.settled(displayed, window)
    }
}

/// The plan and viewport for `zoom` (`None`: fitted) of an image `displayed` in `window`.
pub(crate) fn layout(
    zoom: Option<Zoom>,
    displayed: Size,
    window: Size,
) -> (Plan, Option<Viewport>) {
    match zoom {
        None => (Plan { window, image: fit(displayed, window) }, None),
        Some(z) => {
            let v = z.viewport(displayed, window);
            (Plan { window, image: v.image }, Some(v))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Zoom, fit_scale, layout};
    use cartouche_format::Size;

    fn s(w: u32, h: u32) -> Size {
        Size::new(w, h).unwrap()
    }

    #[test]
    fn fitted_is_no_viewport_and_never_upscales() {
        assert_eq!(fit_scale(s(100, 50), s(400, 400)), 1.0);
        assert_eq!(fit_scale(s(800, 400), s(400, 400)), 0.5);
        let (plan, view) = layout(None, s(800, 400), s(400, 400));
        assert_eq!((plan.image, view), (s(400, 200), None));
    }

    #[test]
    fn actual_size_centres_then_clamps_at_the_edges() {
        let z = Zoom { scale: 1.0, centre: (400.0, 200.0) };
        let v = z.viewport(s(800, 400), s(400, 300));
        assert_eq!(v.image, s(800, 400));
        assert_eq!(v.origin, (-200, -50), "the image's centre mid-window");
        let left = Zoom { scale: 1.0, centre: (0.0, 200.0) }.viewport(s(800, 400), s(400, 300));
        assert_eq!(left.origin.0, 0, "no gap at the left edge");
        let right = Zoom { scale: 1.0, centre: (9999.0, 200.0) }.viewport(s(800, 400), s(400, 300));
        assert_eq!(right.origin.0, 400 - 800, "no gap at the right edge");
        let small = Zoom { scale: 1.0, centre: (0.0, 0.0) }.viewport(s(100, 50), s(400, 300));
        assert_eq!(small.origin, (150, 125), "smaller than the window: centred");
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_still() {
        let (displayed, window) = (s(2000, 1000), s(400, 300));
        // From fitted (0.2), zoom to 1.0 about window point (100, 150).
        let fitted = Zoom::fitted(displayed, window);
        let before = fitted.viewport(displayed, window);
        let image_x = (100.0 - super::real(before.origin.0)) / fitted.scale;
        let z = Zoom::about(None, 1.0, (100.0, 150.0), displayed, window).unwrap();
        let after = z.viewport(displayed, window);
        let still_x = super::real(after.origin.0) + image_x * z.scale;
        assert!((still_x - 100.0).abs() <= 1.0, "{still_x}");
    }

    #[test]
    fn zoom_is_clamped_between_fit_and_32x_and_fit_is_none() {
        let (displayed, window) = (s(2000, 1000), s(400, 300));
        assert_eq!(
            Zoom::about(None, 0.01, (0.0, 0.0), displayed, window),
            None,
            "below fit is fit"
        );
        let max = Zoom::about(None, 1000.0, (200.0, 150.0), displayed, window).unwrap();
        assert_eq!(max.scale, 32.0);
    }

    #[test]
    fn fit_is_bound_by_whichever_axis_is_tighter() {
        assert_eq!(fit_scale(s(400, 800), s(400, 400)), 0.5, "height-bound");
        assert_eq!(fit_scale(s(800, 200), s(400, 400)), 0.5, "width-bound");
        let f = Zoom::fitted(s(800, 600), s(400, 400));
        assert_eq!((f.scale, f.centre), (0.5, (400.0, 300.0)));
    }

    #[test]
    fn a_viewport_scales_both_axes() {
        let v = Zoom { scale: 2.5, centre: (40.0, 30.0) }.viewport(s(80, 60), s(100, 50));
        assert_eq!(v.image, s(200, 150));
        // The centre (40, 30) is image pixel (100, 75) at 250%: mid-window is (50, 25).
        assert_eq!(v.origin, (50 - 100, 25 - 75));
    }

    /// Where image point `p` (full-resolution displayed coordinates) is in the window.
    fn on_screen(z: Zoom, p: (f64, f64), displayed: Size, window: Size) -> (f64, f64) {
        let v = z.viewport(displayed, window);
        (super::real(v.origin.0) + p.0 * z.scale, super::real(v.origin.1) + p.1 * z.scale)
    }

    #[test]
    fn every_zoom_keeps_the_point_under_the_pointer_on_both_axes() {
        let (displayed, window) = (s(3000, 2000), s(600, 400));
        let mut zoom = None;
        // In from fit, further in, then out: the pointer off-centre on both axes each time.
        for (scale, at) in [(0.5, (150.0, 120.0)), (1.5, (420.0, 90.0)), (0.8, (300.0, 330.0))] {
            let before = zoom.unwrap_or_else(|| Zoom::fitted(displayed, window));
            let v = before.viewport(displayed, window);
            let point = (
                (at.0 - super::real(v.origin.0)) / before.scale,
                (at.1 - super::real(v.origin.1)) / before.scale,
            );
            let after = Zoom::about(zoom, scale, at, displayed, window).unwrap();
            assert_eq!(after.scale, scale);
            let (x, y) = on_screen(after, point, displayed, window);
            assert!(
                (x - at.0).abs() <= 1.0 && (y - at.1).abs() <= 1.0,
                "{scale}: ({x}, {y}) not {at:?}"
            );
            zoom = Some(after);
        }
    }

    #[test]
    fn a_clamped_pan_settles_so_panning_back_moves_at_once() {
        let (displayed, window) = (s(800, 600), s(400, 300));
        let z = Zoom { scale: 2.0, centre: (400.0, 300.0) };
        // Far past the top-left corner, then back by 30 and 20 screen pixels.
        let stuck = z.panned(5000.0, 5000.0, displayed, window);
        assert_eq!(stuck.viewport(displayed, window).origin, (0, 0));
        let back = stuck.panned(-30.0, -20.0, displayed, window);
        assert_eq!(back.viewport(displayed, window).origin, (-30, -20));
    }

    #[test]
    fn panning_moves_by_screen_pixels_and_stops_at_the_edges() {
        let (displayed, window) = (s(800, 400), s(400, 300));
        let z = Zoom { scale: 1.0, centre: (400.0, 200.0) };
        let moved = z.panned(50.0, 0.0, displayed, window);
        assert_eq!(moved.viewport(displayed, window).origin.0, -150);
        let far = z.panned(10_000.0, 0.0, displayed, window);
        assert_eq!(far.viewport(displayed, window).origin.0, 0, "stopped at the left edge");
    }
}
