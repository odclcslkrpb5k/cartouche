//! A generated test image, rendered through the same frame path as a decoded one: the flicker
//! gate's pixel source (docs/plan.md §6) until real formats arrive in M2, and after.
//!
//! The formula is deliberately trivial so an independent implementation (tools/reference-pattern,
//! in Python) reproduces it exactly: for image pixel (x, y) of a w×h image,
//! red = x·255 / (w−1), green = y·255 / (h−1) (integer division; 0 when the side is 1), and blue
//! is 0 or 255 in a 16-pixel checkerboard, so a half-drawn or shifted frame cannot pass for the
//! final one. The image sits centred in the frame, offset ((W−w)/2, (H−h)/2) rounded down, on the
//! background colour.

use crate::Plan;
use cartouche_format::PixelLayout;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSizeMismatch {
    pub expected: usize,
    pub actual: usize,
}

impl fmt::Display for FrameSizeMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame buffer is {} bytes, the plan needs {}", self.actual, self.expected)
    }
}

impl std::error::Error for FrameSizeMismatch {}

/// The byte length of a frame for `plan`'s window: width × height × 4.
#[must_use]
pub fn frame_len(plan: Plan) -> Option<usize> {
    let pixels = usize::try_from(plan.window.pixels()).ok()?;
    pixels.checked_mul(4)
}

fn ramp(i: u32, n: u32) -> u8 {
    let top = n.saturating_sub(1);
    let v = i.saturating_mul(255).checked_div(top).unwrap_or(0);
    u8::try_from(v).unwrap_or(u8::MAX)
}

/// The pattern's colour at image pixel (`x`, `y`) of a `w`×`h` image.
#[must_use]
pub fn pattern_rgb(x: u32, y: u32, w: u32, h: u32) -> [u8; 3] {
    let checker = ((x / 16) ^ (y / 16)) & 1 == 1;
    [ramp(x, w), ramp(y, h), if checker { 255 } else { 0 }]
}

/// Fills the whole frame with `background`: the error state until the logo exists (docs/plan.md
/// §4.6, M7).
pub fn render_background(layout: PixelLayout, background: [u8; 3], frame: &mut [u8]) {
    let [r, g, b] = background;
    frame.as_chunks_mut::<4>().0.fill(layout.encode(r, g, b));
}

/// Writes the whole frame for `plan`: the pattern centred on `background`, in `layout`.
///
/// # Errors
/// [`FrameSizeMismatch`] if `frame` is not exactly [`frame_len`] bytes.
pub fn render_pattern(
    plan: Plan,
    layout: PixelLayout,
    background: [u8; 3],
    frame: &mut [u8],
) -> Result<(), FrameSizeMismatch> {
    let expected = frame_len(plan).unwrap_or(usize::MAX);
    if frame.len() != expected {
        return Err(FrameSizeMismatch { expected, actual: frame.len() });
    }
    let (ww, wh) = (plan.window.width(), plan.window.height());
    let (iw, ih) = (plan.image.width(), plan.image.height());
    let (ox, oy) = (ww.saturating_sub(iw) / 2, wh.saturating_sub(ih) / 2);
    let [br, bg, bb] = background;
    let back = layout.encode(br, bg, bb);
    let row_bytes = usize::try_from(ww).unwrap_or(usize::MAX).saturating_mul(4);
    // Per column, once: the red ramp and the checker column (the same values `pattern_rgb`
    // computes per pixel, which made the floor case cost 13 ms of divisions; M2 measurement).
    let columns: Vec<(u8, u32)> = (0..iw).map(|ix| (ramp(ix, iw), (ix / 16) & 1)).collect();
    let (left, image_w) = (usize::try_from(ox).unwrap_or(0), columns.len());
    for (y, row) in (0u32..).zip(frame.chunks_exact_mut(row_bytes)) {
        let (pixels, _rest) = row.as_chunks_mut::<4>();
        let Some(iy) = y.checked_sub(oy).filter(|&iy| iy < ih) else {
            pixels.fill(back);
            continue;
        };
        let (green, checker_row) = (ramp(iy, ih), (iy / 16) & 1);
        let right = left.saturating_add(image_w).min(pixels.len());
        pixels.get_mut(..left.min(pixels.len())).unwrap_or_default().fill(back);
        pixels.get_mut(right..).unwrap_or_default().fill(back);
        let inside = pixels.get_mut(left.min(right)..right).unwrap_or_default();
        for (px, &(red, checker_column)) in inside.iter_mut().zip(&columns) {
            let blue = if checker_column ^ checker_row == 1 { 255 } else { 0 };
            *px = layout.encode(red, green, blue);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{FrameSizeMismatch, frame_len, pattern_rgb, render_pattern};
    use crate::{MinSize, plan};
    use cartouche_format::{PixelLayout, Size};

    #[test]
    fn the_checker_is_an_exclusive_or_of_square_indices() {
        // Square (1, 1): 1 ^ 1 = 0, a dark square (an inclusive or would make it light).
        assert_eq!(pattern_rgb(16, 16, 100, 100)[2], 0);
        assert_eq!(pattern_rgb(16, 0, 100, 100)[2], 255);
        let e = FrameSizeMismatch { expected: 8, actual: 4 };
        assert_eq!(e.to_string(), "frame buffer is 4 bytes, the plan needs 8");
    }

    #[test]
    fn every_pixel_is_the_reference_pattern_or_the_background() {
        // A 37x21 image in a 64x40 floor: odd margins on both axes, partial checker squares.
        let p = plan(
            Size::new(37, 21).unwrap(),
            Size::new(500, 500).unwrap(),
            MinSize { width: Some(64), height: Some(40) },
        );
        let mut frame = vec![0u8; frame_len(p).unwrap()];
        render_pattern(p, PixelLayout::Bgrx, [1, 2, 3], &mut frame).unwrap();
        let (ox, oy) = ((64 - 37) / 2, (40 - 21) / 2);
        for y in 0..40u32 {
            for x in 0..64u32 {
                let at = usize::try_from((y * 64 + x) * 4).unwrap();
                let want = if (ox..ox + 37).contains(&x) && (oy..oy + 21).contains(&y) {
                    let [r, g, b] = pattern_rgb(x - ox, y - oy, 37, 21);
                    [b, g, r, 0xff]
                } else {
                    [3, 2, 1, 0xff]
                };
                assert_eq!(frame[at..at + 4], want, "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn pattern_corners_and_checker() {
        assert_eq!(pattern_rgb(0, 0, 100, 50), [0, 0, 0]);
        // (99 / 16) ^ (49 / 16) = 6 ^ 3 is odd: a light square.
        assert_eq!(pattern_rgb(99, 49, 100, 50), [255, 255, 255]);
        assert_eq!(pattern_rgb(16, 0, 100, 50), [41, 0, 255]);
        assert_eq!(pattern_rgb(0, 0, 1, 1), [0, 0, 0]);
    }

    #[test]
    fn the_image_is_centred_on_the_background() {
        // A 2x2 image in the 128x128 minimum window: offset (63, 63).
        let p = plan(Size::new(2, 2).unwrap(), Size::new(1000, 1000).unwrap(), MinSize::default());
        let mut frame = vec![0u8; frame_len(p).unwrap()];
        render_pattern(p, PixelLayout::Bgrx, [10, 20, 30], &mut frame).unwrap();
        let at = |x: usize, y: usize| &frame[(y * 128 + x) * 4..(y * 128 + x) * 4 + 4];
        assert_eq!(at(0, 0), [30, 20, 10, 0xff]);
        assert_eq!(at(62, 63), [30, 20, 10, 0xff]);
        assert_eq!(at(63, 63), [0, 0, 0, 0xff]); // image (0, 0)
        assert_eq!(at(64, 64), [0, 255, 255, 0xff]); // image (1, 1): rgb(255, 255, 0) as BGRX
        assert_eq!(at(65, 64), [30, 20, 10, 0xff]);
    }

    #[test]
    fn a_wrong_sized_buffer_is_refused() {
        // The 128-pixel floor is clamped to the 100x100 area.
        let p = plan(Size::new(4, 4).unwrap(), Size::new(100, 100).unwrap(), MinSize::default());
        let mut frame = vec![0u8; 7];
        let err = render_pattern(p, PixelLayout::Bgrx, [0, 0, 0], &mut frame).unwrap_err();
        assert_eq!(err, FrameSizeMismatch { expected: 100 * 100 * 4, actual: 7 });
    }
}
