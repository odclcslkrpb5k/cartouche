//! A decoded raster to a finished frame (docs/plan.md §4.3), in the order M0b's measurements
//! chose: resample to the target in stored axes, convert colour to sRGB at that size (2-3 ms
//! there, 61-72 ms at full size), then one write that folds in the orientation, composites alpha
//! over the background and places the image centred in the frame.

use crate::{Plan, pattern::FrameSizeMismatch, pattern::frame_len, stored_target};
use cartouche_format::{Channels, Orientation, PixelLayout, Raster, Size};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    Frame(FrameSizeMismatch),
    /// The resampler refused its input (a mismatched buffer: a bug, not the file's fault).
    Resample,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frame(e) => e.fmt(f),
            Self::Resample => f.write_str("the resampler refused the decoded image"),
        }
    }
}

impl std::error::Error for RenderError {}

/// What a render did, for the timeline and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rendered {
    /// The size resampled to, in stored axes.
    pub resampled: Size,
    /// Whether an embedded colour profile was applied.
    pub colour_managed: bool,
    /// Microseconds spent resampling, converting colour, and writing the frame (for the
    /// timeline: docs/plan.md §1 asks where the time goes).
    pub micros: [u32; 3],
}

/// Microseconds since `start`, saturating.
fn micros_since(start: std::time::Instant) -> u32 {
    u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX)
}

/// `raster` turned to its display orientation, pixel for pixel: for images that are used as they
/// are, such as the transparency underlay (M2 review: it ignored its own EXIF orientation).
/// `None` only if the raster's own size and pixels disagree.
#[must_use]
pub fn orient(raster: &Raster, orientation: Orientation) -> Option<Raster> {
    if orientation == Orientation::Identity {
        return Some(raster.clone());
    }
    let stored = raster.size;
    let shown = orientation.display_size(stored);
    let n = raster.channels.count();
    let mut out = vec![0u8; raster.pixels.len()];
    for (i, px) in raster.pixels.chunks_exact(n).enumerate() {
        let i = u32::try_from(i).ok()?;
        let (x, y) = (i.checked_rem(stored.width())?, i.checked_div(stored.width())?);
        let (dx, dy) = orientation.map_pixel(stored, x, y)?;
        let at = u64::from(dy).checked_mul(u64::from(shown.width()))?.checked_add(u64::from(dx))?;
        let at = usize::try_from(at).ok()?;
        let start = at.checked_mul(n)?;
        out.get_mut(start..start.checked_add(n)?)?.copy_from_slice(px);
    }
    Raster::new(shown, raster.channels, out).ok()
}

/// Renders `raster` (stored axes) for `plan`, shown with `orientation` (the file's, composed with
/// the view's), on `background`, into `frame`.
///
/// # Errors
/// [`RenderError::Frame`] if `frame` is not the plan's size; [`RenderError::Resample`] on a
/// raster whose buffer does not match its size.
pub fn render_image(
    raster: &Raster,
    icc: Option<&[u8]>,
    orientation: Orientation,
    plan: Plan,
    layout: PixelLayout,
    backdrop: &Backdrop,
    frame: &mut [u8],
) -> Result<Rendered, RenderError> {
    // The whole image, centred: the viewport of a fitted image.
    let centre = |window: u32, image: u32| {
        i64::from(window.saturating_sub(image).checked_div(2).unwrap_or(0))
    };
    let view = Viewport {
        image: plan.image,
        origin: (
            centre(plan.window.width(), plan.image.width()),
            centre(plan.window.height(), plan.image.height()),
        ),
    };
    render_view(raster, icc, orientation, plan.window, view, layout, backdrop, frame)
}

/// Renders `raster` repeated edge to edge at 1:1 across `window`, anchored at its top-left
/// corner, so the grid never moves as the window grows (docs/plan.md §4.5, tiling). One tile is
/// rendered (with the orientation, colour management and underlay, as untiled) and then copied.
///
/// # Errors
/// As [`render_view`].
pub fn render_tiled(
    raster: &Raster,
    icc: Option<&[u8]>,
    orientation: Orientation,
    window: Size,
    layout: PixelLayout,
    backdrop: &Backdrop,
    frame: &mut [u8],
) -> Result<Rendered, RenderError> {
    let expected = frame_len(Plan { window, image: window }).unwrap_or(usize::MAX);
    if frame.len() != expected {
        return Err(RenderError::Frame(FrameSizeMismatch { expected, actual: frame.len() }));
    }
    // One tile: the raster at 1:1, as turned.
    let tile = orientation.display_size(raster.size);
    let mut one = vec![0u8; frame_len(Plan { window: tile, image: tile }).unwrap_or(0)];
    let view = Viewport { image: tile, origin: (0, 0) };
    let rendered = render_view(raster, icc, orientation, tile, view, layout, backdrop, &mut one)?;
    let window_row = usize::try_from(window.width()).unwrap_or(usize::MAX).saturating_mul(4);
    let tile_row = usize::try_from(tile.width()).unwrap_or(usize::MAX).saturating_mul(4);
    let rows = one.chunks_exact(tile_row).cycle();
    for (dst, src) in frame.chunks_exact_mut(window_row).zip(rows) {
        for piece in dst.chunks_mut(tile_row) {
            if let Some(part) = src.get(..piece.len()) {
                piece.copy_from_slice(part);
            }
        }
    }
    Ok(rendered)
}

/// The image as a zoomed view shows it: `image` is its whole displayed size at this zoom (it may
/// exceed the window), `origin` its top-left corner in window coordinates (negative when the
/// view is panned into it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub image: Size,
    pub origin: (i64, i64),
}

/// Renders the part of `raster` (stored axes) that `view` puts inside `window`: only that part is
/// cropped from the source and resampled, so a 400% view of a 12 MP image resamples one window,
/// not 190 MP (docs/plan.md §4.5). Nearest neighbour from 300% up, so pixels stay crisp; Lanczos3
/// below. The rest of the window is the margin colour.
///
/// # Errors
/// [`RenderError::Frame`] if `frame` is not `window`'s size; [`RenderError::Resample`] on a
/// raster whose buffer does not match its size.
#[expect(clippy::too_many_arguments, reason = "a render's inputs, as render_image's plus the view")]
pub fn render_view(
    raster: &Raster,
    icc: Option<&[u8]>,
    orientation: Orientation,
    window: Size,
    view: Viewport,
    layout: PixelLayout,
    backdrop: &Backdrop,
    frame: &mut [u8],
) -> Result<Rendered, RenderError> {
    let expected = frame_len(Plan { window, image: window }).unwrap_or(usize::MAX);
    if frame.len() != expected {
        return Err(RenderError::Frame(FrameSizeMismatch { expected, actual: frame.len() }));
    }
    // The visible part of the displayed image, in its own coordinates: (start, length).
    let (ox, oy) = view.origin;
    let clip = |origin: i64, image: u32, window: u32| {
        let start = origin.saturating_neg().clamp(0, i64::from(image));
        let end = i64::from(window).saturating_sub(origin).clamp(start, i64::from(image));
        let start32 = u32::try_from(start).unwrap_or(0);
        (start32, u32::try_from(end.saturating_sub(start)).unwrap_or(0))
    };
    let (vx, vw) = clip(ox, view.image.width(), window.width());
    let (vy, vh) = clip(oy, view.image.height(), window.height());
    let place = |origin: i64, start: u32| {
        u32::try_from(origin.saturating_add(i64::from(start))).unwrap_or(0)
    };
    let at = (place(ox, vx), place(oy, vy));
    if Size::new(vw, vh).is_none() {
        // Nothing of the image is in the window: the margin colour alone.
        let [r, g, b] = backdrop.margin;
        frame.as_chunks_mut::<4>().0.fill(layout.encode(r, g, b));
        return Ok(Rendered { resampled: window, colour_managed: false, micros: [0; 3] });
    }
    // The visible rectangle in stored axes, at the zoomed size: its corners mapped back through
    // the orientation.
    let target = stored_target(view.image, orientation);
    let back = orientation.inverse();
    let last = |start: u32, len: u32| start.saturating_add(len).saturating_sub(1);
    let a = back.map_pixel(view.image, vx, vy).ok_or(RenderError::Resample)?;
    let b = back.map_pixel(view.image, last(vx, vw), last(vy, vh)).ok_or(RenderError::Resample)?;
    let (sx, sy) = (a.0.min(b.0), a.1.min(b.1));
    let span = |p: u32, q: u32, from: u32| p.max(q).saturating_sub(from).saturating_add(1);
    let piece = Size::new(span(a.0, b.0, sx), span(a.1, b.1, sy)).ok_or(RenderError::Resample)?;
    // ...and in the source raster, which may be smaller or larger than the zoomed size.
    let fx = f64::from(raster.size.width()) / f64::from(target.width());
    let fy = f64::from(raster.size.height()) / f64::from(target.height());
    let (left, width) = crop_span(raster.size.width(), fx, sx, piece.width());
    let (top, height) = crop_span(raster.size.height(), fy, sy, piece.height());
    let crop = (left, top, width, height);
    let start = std::time::Instant::now();
    let resampled_pixels = resample_crop(raster, piece, crop, fx <= 1.0 / 3.0)?;
    let resampled = micros_since(start);
    let start = std::time::Instant::now();
    let converted = icc.and_then(|profile| to_srgb(profile, raster.channels, &resampled_pixels));
    let colour_managed = converted.is_some();
    let pixels: &[u8] = converted.as_deref().unwrap_or(&resampled_pixels);
    let coloured = micros_since(start);
    let start = std::time::Instant::now();
    write(
        pixels,
        raster.channels,
        piece,
        orientation,
        window,
        at,
        view.origin,
        layout,
        backdrop,
        frame,
    );
    let written = micros_since(start);
    Ok(Rendered { resampled: piece, colour_managed, micros: [resampled, coloured, written] })
}

/// The side of a transparency checker square, in screen pixels.
pub const CHECKER_SIDE: u32 = 16;

/// What shows through transparent pixels (owner, 2026-12-12; docs/plan.md §4.9).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Underlay {
    /// Black and white squares of [`CHECKER_SIDE`], anchored at the image's top-left corner,
    /// which is white.
    #[default]
    Checker,
    Colour([u8; 3]),
    /// An image, tiled at 1:1 from the image's top-left corner; its alpha is ignored.
    Image(Raster),
}

impl Underlay {
    /// The underlay's colour at (`x`, `y`) relative to the shown image's top-left corner.
    fn at(&self, x: u32, y: u32) -> [u8; 3] {
        match self {
            Self::Checker => {
                if ((x / CHECKER_SIDE) ^ (y / CHECKER_SIDE)) & 1 == 0 {
                    [255, 255, 255]
                } else {
                    [0, 0, 0]
                }
            }
            Self::Colour(colour) => *colour,
            Self::Image(tile) => {
                let column = x.checked_rem(tile.size.width()).unwrap_or(0);
                let line = y.checked_rem(tile.size.height()).unwrap_or(0);
                let channels = tile.channels.count();
                let offset = usize::try_from(line)
                    .ok()
                    .and_then(|line| line.checked_mul(usize::try_from(tile.size.width()).ok()?))
                    .and_then(|start| start.checked_add(usize::try_from(column).ok()?))
                    .and_then(|pixel| pixel.checked_mul(channels));
                match offset.and_then(|o| tile.pixels.get(o..o.checked_add(3)?)) {
                    Some(&[red, green, blue]) => [red, green, blue],
                    _ => [0, 0, 0],
                }
            }
        }
    }
}

/// The colour around the image (the margins), and what shows through its transparent pixels.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Backdrop {
    pub margin: [u8; 3],
    pub underlay: Underlay,
}

/// One axis of a crop in source pixels: `count` target pixels from `start`, at `scale` source
/// pixels a target pixel, kept inside the `source` pixels there are. Unclamped, `scale × target`
/// can come out a hair over the source (1133 / 987 × 987 > 1133 in floating point, about one
/// size pair in 25), and the resampler refuses a crop past the image (owner's test, M7: a
/// 507×595 image failed in some windows and not others).
fn crop_span(source: u32, scale: f64, start: u32, count: u32) -> (f64, f64) {
    let source = f64::from(source);
    let from = (f64::from(start) * scale).clamp(0.0, source);
    let len = (f64::from(count) * scale).min(source - from);
    (from, len)
}

/// The `crop` (left, top, width, height in source pixels, fractional) of `raster` resampled to
/// `target`: borrowed when it is the whole raster at its own size (M2 review: it was copied).
/// Nearest neighbour when `nearest` (a zoom of 300% or more), Lanczos3 otherwise; alpha is
/// premultiplied for the filter and divided out after (`fast_image_resize`'s default for 4-channel
/// images), so edges get no dark fringe.
fn resample_crop(
    raster: &Raster,
    target: Size,
    crop: (f64, f64, f64, f64),
    nearest: bool,
) -> Result<std::borrow::Cow<'_, [u8]>, RenderError> {
    let whole = (0.0, 0.0, f64::from(raster.size.width()), f64::from(raster.size.height()));
    if raster.size == target && crop == whole {
        return Ok(std::borrow::Cow::Borrowed(&raster.pixels));
    }
    let kind = match raster.channels {
        Channels::Rgb => PixelType::U8x3,
        Channels::Rgba => PixelType::U8x4,
    };
    let src = ImageRef::new(raster.size.width(), raster.size.height(), &raster.pixels, kind)
        .map_err(|_e| RenderError::Resample)?;
    let mut dst = Image::new(target.width(), target.height(), kind);
    let alg =
        if nearest { ResizeAlg::Nearest } else { ResizeAlg::Convolution(FilterType::Lanczos3) };
    let (left, top, width, height) = crop;
    let options = ResizeOptions::new().resize_alg(alg).crop(left, top, width, height);
    Resizer::new().resize(&src, &mut dst, &options).map_err(|_e| RenderError::Resample)?;
    Ok(std::borrow::Cow::Owned(dst.into_vec()))
}

/// The whole raster resampled to `target` (the tests' reference path).
#[cfg(test)]
fn resample(raster: &Raster, target: Size) -> Result<std::borrow::Cow<'_, [u8]>, RenderError> {
    let whole = (0.0, 0.0, f64::from(raster.size.width()), f64::from(raster.size.height()));
    resample_crop(raster, target, whole, false)
}

/// `pixels` converted from `profile` to sRGB; `None` if the profile does not parse or does not
/// describe RGB (a mismatched profile is ignored, docs/plan.md §5), or if the conversion leaves
/// every colour of a 16-level cube unchanged: an sRGB profile (common in camera files) costs a
/// 4096-pixel probe instead of a whole-frame pass (docs/plan.md §4.3).
fn to_srgb(profile: &[u8], channels: Channels, pixels: &[u8]) -> Option<Vec<u8>> {
    let source = moxcms::ColorProfile::new_from_slice(profile).ok()?;
    let layout = match channels {
        Channels::Rgb => moxcms::Layout::Rgb,
        Channels::Rgba => moxcms::Layout::Rgba,
    };
    let srgb = moxcms::ColorProfile::new_srgb();
    let transform = source
        .create_transform_8bit(layout, &srgb, layout, moxcms::TransformOptions::default())
        .ok()?;
    let probe = identity_probe(channels);
    let mut probed = vec![0u8; probe.len()];
    transform.transform(&probe, &mut probed).ok()?;
    if probed == probe {
        return None;
    }
    let mut out = vec![0u8; pixels.len()];
    transform.transform(pixels, &mut out).ok()?;
    Some(out)
}

/// Fills everything outside the image's rectangle (at `origin`, `shown` in size) with `back`:
/// the image covers the rest, so it is written once, not filled and then overwritten (M2
/// review: for a window the image's size the whole fill was wasted).
fn fill_margins(
    frame: &mut [[u8; 4]],
    back: [u8; 4],
    window_w: usize,
    origin: (u32, u32),
    shown: Size,
) {
    let to_usize = |v: u32| usize::try_from(v).unwrap_or(usize::MAX);
    let (ox, oy) = (to_usize(origin.0), to_usize(origin.1));
    let (iw, ih) = (to_usize(shown.width()), to_usize(shown.height()));
    for (y, row) in frame.chunks_mut(window_w.max(1)).enumerate() {
        if y < oy || y >= oy.saturating_add(ih) {
            row.fill(back);
        } else {
            let right = ox.saturating_add(iw).min(row.len());
            row.get_mut(..ox.min(row.len())).unwrap_or_default().fill(back);
            row.get_mut(right..).unwrap_or_default().fill(back);
        }
    }
}

/// Every colour of a 16-level RGB cube (0, 17, … 255 on each channel), opaque.
fn identity_probe(channels: Channels) -> Vec<u8> {
    let levels = (0u8..16).map(|l| l.saturating_mul(17));
    let mut out = Vec::with_capacity(4096_usize.saturating_mul(channels.count()));
    for r in levels.clone() {
        for g in levels.clone() {
            for b in levels.clone() {
                out.extend_from_slice(&[r, g, b]);
                if channels == Channels::Rgba {
                    out.push(255);
                }
            }
        }
    }
    out
}

/// `colour` over `background` at `alpha`, rounded.
fn over(colour: u8, background: u8, alpha: u8) -> u8 {
    let (c, b, a) = (u16::from(colour), u16::from(background), u16::from(alpha));
    let mixed = c.saturating_mul(a).saturating_add(b.saturating_mul(255u16.saturating_sub(a)));
    u8::try_from(mixed.saturating_add(127) / 255).unwrap_or(u8::MAX)
}

#[expect(
    clippy::too_many_arguments,
    reason = "one pass over the frame; the inputs are its parameters"
)]
fn write(
    pixels: &[u8],
    channels: Channels,
    stored: Size,
    orientation: Orientation,
    window: Size,
    at: (u32, u32),
    anchor: (i64, i64),
    layout: PixelLayout,
    backdrop: &Backdrop,
    frame: &mut [u8],
) {
    let [back_r, back_g, back_b] = backdrop.margin;
    let back = layout.encode(back_r, back_g, back_b);
    let (frame_px, _rest) = frame.as_chunks_mut::<4>();
    let shown = orientation.display_size(stored);
    let (ox, oy) = at;
    let window_w = usize::try_from(window.width()).unwrap_or(usize::MAX);
    fill_margins(frame_px, back, window_w, (ox, oy), shown);
    let n = channels.count();
    // Every orientation is affine in pixel indices: the frame index of stored pixel (x, y) is
    // origin + x·step_x + y·step_y. The three constants come from the reference mapping
    // (`Orientation::map_pixel`, tested against the EXIF table) at (0,0), (1,0) and (0,1), so the
    // loop below does no per-pixel mapping. (M2 profile: the per-pixel mapping was 14% of opening
    // a 12 MP JPEG.) Indices are computed wrapping and every store is bounds-checked by `get_mut`,
    // so a wrong constant can only drop pixels, never write outside the frame.
    let index = |x: u32, y: u32| -> Option<isize> {
        let (dx, dy) = orientation.map_pixel(stored, x, y)?;
        let fx = isize::try_from(dx.saturating_add(ox)).ok()?;
        let fy = isize::try_from(dy.saturating_add(oy)).ok()?;
        fy.checked_mul(isize::try_from(window_w).ok()?)?.checked_add(fx)
    };
    let Some(origin) = index(0, 0) else { return };
    let step_x = index(1, 0).map_or(0, |i| i.wrapping_sub(origin));
    let step_y = index(0, 1).map_or(0, |i| i.wrapping_sub(origin));
    let row_len = usize::try_from(stored.width()).unwrap_or(usize::MAX).saturating_mul(n);
    let mut row_start = origin;
    for row in pixels.chunks_exact(row_len) {
        let mut at = row_start;
        for px in row.chunks_exact(n) {
            let colour = match *px {
                [red, green, blue] | [red, green, blue, 255] => {
                    Some(layout.encode(red, green, blue))
                }
                [red, green, blue, alpha] => {
                    // The underlay at this pixel's place in the whole image, which may start off
                    // the window when zoomed (frame index back to coordinates; only for pixels
                    // that are not fully opaque).
                    let place = usize::try_from(at).ok().and_then(|i| {
                        let fx = i64::try_from(i.checked_rem(window_w)?).ok()?;
                        let fy = i64::try_from(i.checked_div(window_w)?).ok()?;
                        let x = u32::try_from(fx.checked_sub(anchor.0)?).ok()?;
                        let y = u32::try_from(fy.checked_sub(anchor.1)?).ok()?;
                        Some((x, y))
                    });
                    let [ur, ug, ub] =
                        place.map_or(backdrop.margin, |(x, y)| backdrop.underlay.at(x, y));
                    Some(layout.encode(
                        over(red, ur, alpha),
                        over(green, ug, alpha),
                        over(blue, ub, alpha),
                    ))
                }
                _ => None,
            };
            if let (Some(colour), Some(dst)) =
                (colour, usize::try_from(at).ok().and_then(|i| frame_px.get_mut(i)))
            {
                *dst = colour;
            }
            at = at.wrapping_add(step_x);
        }
        row_start = row_start.wrapping_add(step_y);
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test arithmetic on small, known values"
)]
mod tests {
    use super::{Backdrop, Underlay, orient, over, render_image};
    use crate::{MinSize, plan};
    use cartouche_format::{Channels, Orientation, PixelLayout, Raster, Size};

    #[test]
    fn resampling_gives_the_target_size_and_errors_say_what_happened() {
        let raster =
            Raster::new(Size::new(8, 6).unwrap(), Channels::Rgb, vec![9; 8 * 6 * 3]).unwrap();
        let target = Size::new(4, 3).unwrap();
        assert_eq!(super::resample(&raster, target).unwrap().len(), 4 * 3 * 3);
        assert_eq!(super::resample(&raster, raster.size).unwrap().len(), 8 * 6 * 3);
        assert_eq!(
            super::RenderError::Resample.to_string(),
            "the resampler refused the decoded image"
        );
    }

    /// A `w`×`h` raster whose pixel (x, y) is (x, y, 7): every pixel tells where it came from.
    fn coords(w: u32, h: u32) -> Raster {
        let px: Vec<u8> =
            (0..h).flat_map(|y| (0..w).flat_map(move |x| [x as u8, y as u8, 7])).collect();
        Raster::new(Size::new(w, h).unwrap(), Channels::Rgb, px).unwrap()
    }

    /// The RGB of window pixel (x, y) in a BGRX `frame` `w` wide.
    fn rgb_at(frame: &[u8], w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [frame[i + 2], frame[i + 1], frame[i]]
    }

    #[test]
    fn a_panned_one_to_one_view_shows_exactly_the_window_it_covers() {
        use super::{Viewport, render_view};
        let raster = coords(100, 80);
        let window = Size::new(30, 20).unwrap();
        // The image at its own size, its top-left 40 left of and 25 above the window's.
        let view = Viewport { image: raster.size, origin: (-40, -25) };
        let mut frame = vec![0u8; 30 * 20 * 4];
        render_view(
            &raster,
            None,
            Orientation::Identity,
            window,
            view,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        for (x, y) in [(0, 0), (29, 19), (10, 5)] {
            assert_eq!(rgb_at(&frame, 30, x, y), [(x + 40) as u8, (y + 25) as u8, 7], "({x},{y})");
        }
    }

    #[test]
    fn four_hundred_percent_is_blocks_of_one_source_pixel_each() {
        use super::{Viewport, render_view};
        // Neighbours far apart in value (a ramp would not do: filtering a ramp rounds to the
        // same blocks as nearest neighbour does).
        let scramble =
            |x: u32, y: u32| [(x * 97 + y * 31) as u8 % 251, (x * 13 + y * 181) as u8, 7];
        let px: Vec<u8> = (0..10).flat_map(|y| (0..10).flat_map(move |x| scramble(x, y))).collect();
        let raster = Raster::new(Size::new(10, 10).unwrap(), Channels::Rgb, px).unwrap();
        let window = Size::new(16, 16).unwrap();
        // 400%: the image is 40x40; the window shows source pixels (2..6, 3..7).
        let view = Viewport { image: Size::new(40, 40).unwrap(), origin: (-8, -12) };
        let mut frame = vec![0u8; 16 * 16 * 4];
        render_view(
            &raster,
            None,
            Orientation::Identity,
            window,
            view,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        for y in 0..16u32 {
            for x in 0..16u32 {
                assert_eq!(rgb_at(&frame, 16, x, y), scramble(2 + x / 4, 3 + y / 4), "({x},{y})");
            }
        }
    }

    #[test]
    fn a_rotated_panned_view_maps_each_pixel_through_the_orientation() {
        use super::{Viewport, render_view};
        let raster = coords(40, 30);
        // Turned a quarter: shown 30x40. The window (12x10) sits 5 right, 7 down into it.
        let window = Size::new(12, 10).unwrap();
        let shown = Orientation::Rotate90.display_size(raster.size);
        let view = Viewport { image: shown, origin: (-5, -7) };
        let mut frame = vec![0u8; 12 * 10 * 4];
        render_view(
            &raster,
            None,
            Orientation::Rotate90,
            window,
            view,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        let back = Orientation::Rotate90.inverse();
        for (x, y) in [(0, 0), (11, 9), (6, 3)] {
            let (sx, sy) = back.map_pixel(shown, x + 5, y + 7).unwrap();
            assert_eq!(rgb_at(&frame, 12, x, y), [sx as u8, sy as u8, 7], "({x},{y})");
        }
    }

    #[test]
    fn tiles_repeat_from_the_top_left_at_one_to_one_and_turn_with_the_view() {
        use super::render_tiled;
        let raster = coords(5, 3);
        let window = Size::new(13, 11).unwrap();
        let mut frame = vec![0u8; 13 * 11 * 4];
        let backdrop = Backdrop::default();
        let layout = PixelLayout::Bgrx;
        render_tiled(&raster, None, Orientation::Identity, window, layout, &backdrop, &mut frame)
            .unwrap();
        for y in 0..11u32 {
            for x in 0..13u32 {
                assert_eq!(
                    rgb_at(&frame, 13, x, y),
                    [(x % 5) as u8, (y % 3) as u8, 7],
                    "({x},{y})"
                );
            }
        }
        // Turned a quarter, each tile is 3x5, and each is the turned image.
        render_tiled(&raster, None, Orientation::Rotate90, window, layout, &backdrop, &mut frame)
            .unwrap();
        let shown = Size::new(3, 5).unwrap();
        let back = Orientation::Rotate90.inverse();
        for (x, y) in [(0, 0), (4, 7), (12, 10), (7, 2)] {
            let (sx, sy) = back.map_pixel(shown, x % 3, y % 5).unwrap();
            assert_eq!(rgb_at(&frame, 13, x, y), [sx as u8, sy as u8, 7], "({x},{y})");
        }
    }

    #[test]
    fn two_hundred_percent_is_filtered_not_blocks() {
        use super::{Viewport, render_view};
        // Below 300% pixels are smoothed: on scrambled pixels, the two halves of a would-be
        // 2x2 block differ somewhere.
        let px: Vec<u8> = (0..10u32)
            .flat_map(|y| {
                (0..10u32).flat_map(move |x| [(x * 97 + y * 31) as u8, (y * 181) as u8, 7])
            })
            .collect();
        let raster = Raster::new(Size::new(10, 10).unwrap(), Channels::Rgb, px).unwrap();
        let window = Size::new(16, 16).unwrap();
        let view = Viewport { image: Size::new(20, 20).unwrap(), origin: (0, 0) };
        let mut frame = vec![0u8; 16 * 16 * 4];
        render_view(
            &raster,
            None,
            Orientation::Identity,
            window,
            view,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        let split = (0..8u32)
            .flat_map(|j| (0..8u32).map(move |i| (2 * i, 2 * j)))
            .any(|(x, y)| rgb_at(&frame, 16, x, y) != rgb_at(&frame, 16, x + 1, y));
        assert!(split, "every 2x2 block is one colour: nearest neighbour below 300%");
    }

    #[test]
    fn a_raster_of_the_window_size_still_shows_only_the_part_in_view() {
        use super::{Viewport, render_view};
        // The raster is 8x8 and so is the window, but the view is 200%: the window shows the
        // top-left quarter, enlarged, not the whole raster.
        let raster = coords(8, 8);
        let window = Size::new(8, 8).unwrap();
        let view = Viewport { image: Size::new(16, 16).unwrap(), origin: (0, 0) };
        let mut frame = vec![0u8; 8 * 8 * 4];
        render_view(
            &raster,
            None,
            Orientation::Identity,
            window,
            view,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        let [r, g, _] = rgb_at(&frame, 8, 7, 7);
        assert!(r <= 4 && g <= 4, "({r}, {g}): the corner shows source (3, 3), not (7, 7)");
    }

    #[test]
    fn a_crop_never_reaches_past_its_source_whatever_the_sizes() {
        // Every pair of source and target sizes up to 600, the whole axis from 0, and a
        // window's worth from the middle: the crop stays inside the source (about one pair in
        // 25 overshot by a hair before the clamp).
        for source in 1..=600u32 {
            for target in 1..=600u32 {
                let scale = f64::from(source) / f64::from(target);
                let (from, len) = super::crop_span(source, scale, 0, target);
                assert!(from >= 0.0 && from + len <= f64::from(source), "{source} at {target}");
                let start = target / 3;
                let (from, len) = super::crop_span(source, scale, start, target - start);
                assert!(
                    from >= 0.0 && from + len <= f64::from(source),
                    "{source} at {target}, from {start}"
                );
            }
        }
    }

    #[test]
    fn the_smallest_overshooting_size_pair_renders() {
        // 21 pixels shown at 19: 21 / 19 × 19 > 21 in floating point.
        let raster = coords(21, 21);
        let plan =
            crate::Plan { window: Size::new(19, 19).unwrap(), image: Size::new(19, 19).unwrap() };
        let mut frame = vec![0u8; 19 * 19 * 4];
        render_image(
            &raster,
            None,
            Orientation::Identity,
            plan,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .expect("rendered");
    }

    #[test]
    fn a_view_off_the_window_is_the_margin_colour() {
        use super::{Viewport, render_view};
        let raster = coords(10, 10);
        let view = Viewport { image: raster.size, origin: (50, 50) };
        let mut frame = vec![0u8; 8 * 8 * 4];
        let backdrop = Backdrop { margin: [1, 2, 3], underlay: Underlay::Checker };
        render_view(
            &raster,
            None,
            Orientation::Identity,
            Size::new(8, 8).unwrap(),
            view,
            PixelLayout::Bgrx,
            &backdrop,
            &mut frame,
        )
        .unwrap();
        assert!(frame.chunks(4).all(|p| p == [3, 2, 1, 255]));
    }

    #[test]
    fn orient_moves_every_pixel_where_map_pixel_says() {
        let stored = Size::new(3, 2).unwrap();
        let pixels: Vec<u8> = (0..6u8).flat_map(|v| [v, v, v]).collect();
        let raster = Raster::new(stored, Channels::Rgb, pixels).unwrap();
        for o in Orientation::ALL {
            let out = orient(&raster, o).unwrap();
            assert_eq!(out.size, o.display_size(stored));
            for y in 0..2 {
                for x in 0..3 {
                    let (dx, dy) = o.map_pixel(stored, x, y).unwrap();
                    let at = ((dy * out.size.width() + dx) * 3) as usize;
                    assert_eq!(out.pixels[at], (y * 3 + x) as u8, "{o:?} ({x},{y})");
                }
            }
        }
    }

    fn s(w: u32, h: u32) -> Size {
        Size::new(w, h).unwrap()
    }

    /// A 3x2 raster whose pixels are all different.
    fn raster() -> Raster {
        let px: Vec<u8> = (0u8..6).flat_map(|i| [i * 40, 255 - i * 40, i]).collect();
        Raster::new(s(3, 2), Channels::Rgb, px).unwrap()
    }

    #[test]
    fn every_orientation_lands_each_pixel_where_the_exif_mapping_says() {
        for o in Orientation::ALL {
            let shown = o.display_size(s(3, 2));
            // A window exactly the image's size, no floor: no margins, no resampling.
            let p = plan(shown, s(100, 100), MinSize { width: None, height: None });
            let mut frame = vec![0u8; (shown.pixels() * 4) as usize];
            render_image(
                &raster(),
                None,
                o,
                p,
                PixelLayout::Bgrx,
                &Backdrop::default(),
                &mut frame,
            )
            .unwrap();
            for y in 0..2u32 {
                for x in 0..3u32 {
                    let (dx, dy) = o.map_pixel(s(3, 2), x, y).unwrap();
                    let at = ((dy * shown.width() + dx) * 4) as usize;
                    let i = (y * 3 + x) as u8;
                    assert_eq!(frame[at..at + 3], [i, 255 - i * 40, i * 40], "{o:?} pixel {x},{y}");
                }
            }
        }
    }

    #[test]
    fn every_orientation_lands_each_pixel_inside_margins_and_over_the_underlay() {
        // Margins, a non-identity orientation and alpha together (M2 review: each was tested
        // only alone, so swapping shown for stored in the placement would have passed).
        // Pixel alpha alternates 255 and 0: opaque pixels keep their colour, clear ones show
        // the underlay colour.
        let px: Vec<u8> = (0u8..6)
            .flat_map(|i| [i * 40, 7, i, if i.is_multiple_of(2) { 255 } else { 0 }])
            .collect();
        let r = Raster::new(s(3, 2), Channels::Rgba, px).unwrap();
        let backdrop = Backdrop { margin: [1, 2, 3], underlay: Underlay::Colour([200, 201, 202]) };
        for o in Orientation::ALL {
            let shown = o.display_size(s(3, 2));
            // A floor of 13x9: the margins are uneven on the two axes.
            let p = plan(shown, s(100, 100), MinSize { width: Some(13), height: Some(9) });
            let (ox, oy) = ((13 - shown.width()) / 2, (9 - shown.height()) / 2);
            let mut frame = vec![0u8; (p.window.pixels() * 4) as usize];
            render_image(&r, None, o, p, PixelLayout::Bgrx, &backdrop, &mut frame).unwrap();
            let rgb = |x: u32, y: u32| {
                let at = ((y * 13 + x) * 4) as usize;
                [frame[at + 2], frame[at + 1], frame[at]]
            };
            for y in 0..2u32 {
                for x in 0..3u32 {
                    let (dx, dy) = o.map_pixel(s(3, 2), x, y).unwrap();
                    let i = (y * 3 + x) as u8;
                    let want = if i.is_multiple_of(2) { [i * 40, 7, i] } else { [200, 201, 202] };
                    assert_eq!(rgb(ox + dx, oy + dy), want, "{o:?} pixel {x},{y}");
                }
            }
            let inside = |x: u32, y: u32| {
                (ox..ox + shown.width()).contains(&x) && (oy..oy + shown.height()).contains(&y)
            };
            for y in 0..9 {
                for x in 0..13 {
                    if !inside(x, y) {
                        assert_eq!(rgb(x, y), [1, 2, 3], "{o:?} margin at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn one_pixel_wide_and_tall_rasters_land_correctly_in_every_orientation() {
        for (w, h) in [(1u32, 3u32), (3, 1), (1, 1)] {
            let px: Vec<u8> = (0..w * h).flat_map(|i| [i as u8 * 50, 0, 0]).collect();
            let r = Raster::new(s(w, h), Channels::Rgb, px).unwrap();
            for o in Orientation::ALL {
                let shown = o.display_size(s(w, h));
                let p = plan(shown, s(100, 100), MinSize { width: None, height: None });
                let mut frame = vec![0u8; (shown.pixels() * 4) as usize];
                render_image(&r, None, o, p, PixelLayout::Bgrx, &Backdrop::default(), &mut frame)
                    .unwrap();
                for y in 0..h {
                    for x in 0..w {
                        let (dx, dy) = o.map_pixel(s(w, h), x, y).unwrap();
                        let at = ((dy * shown.width() + dx) * 4) as usize;
                        assert_eq!(
                            frame[at + 2],
                            (y * w + x) as u8 * 50,
                            "{w}x{h} {o:?} ({x},{y})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn alpha_composites_over_a_colour_underlay() {
        assert_eq!(over(255, 0, 255), 255);
        assert_eq!(over(255, 0, 0), 0);
        assert_eq!(over(200, 100, 128), 150);
        let px = vec![255, 0, 0, 128];
        let r = Raster::new(s(1, 1), Channels::Rgba, px).unwrap();
        let p = plan(s(1, 1), s(10, 10), MinSize { width: None, height: None });
        let mut frame = vec![0u8; 4];
        let backdrop = Backdrop { margin: [9, 9, 9], underlay: Underlay::Colour([0, 0, 255]) };
        render_image(&r, None, Orientation::Identity, p, PixelLayout::Bgrx, &backdrop, &mut frame)
            .unwrap();
        assert_eq!(frame, [127, 0, 128, 255]);
    }

    /// A fully transparent `w`×`h` image in a window with margins, over `underlay`; the frame and
    /// the image's offset in it.
    fn transparent(w: u32, h: u32, underlay: Underlay) -> (Vec<u8>, u32, (u32, u32)) {
        let r = Raster::new(s(w, h), Channels::Rgba, vec![0; (w * h * 4) as usize]).unwrap();
        let p = plan(s(w, h), s(1000, 1000), MinSize { width: Some(w + 20), height: Some(h + 10) });
        let mut frame = vec![0u8; (p.window.pixels() * 4) as usize];
        let backdrop = Backdrop { margin: [1, 2, 3], underlay };
        render_image(&r, None, Orientation::Identity, p, PixelLayout::Bgrx, &backdrop, &mut frame)
            .unwrap();
        (frame, p.window.width(), (10, 5))
    }

    #[test]
    fn the_default_checker_is_anchored_to_the_image_and_margins_stay_the_margin_colour() {
        let (frame, ww, (ox, oy)) = transparent(40, 20, Underlay::default());
        let rgb = |x: u32, y: u32| {
            let i = ((y * ww + x) * 4) as usize;
            [frame[i + 2], frame[i + 1], frame[i]]
        };
        assert_eq!(rgb(0, 0), [1, 2, 3], "margin");
        assert_eq!(rgb(ox, oy), [255, 255, 255], "the image's top-left square is white");
        assert_eq!(rgb(ox + 15, oy + 15), [255, 255, 255]);
        assert_eq!(rgb(ox + 16, oy), [0, 0, 0], "the next square is black");
        assert_eq!(rgb(ox, oy + 16), [0, 0, 0]);
        assert_eq!(rgb(ox + 16, oy + 16), [255, 255, 255]);
    }

    #[test]
    fn an_image_underlay_is_tiled_from_the_image_corner() {
        // A 2x1 tile: red, green.
        let tile = Raster::new(s(2, 1), Channels::Rgb, vec![255, 0, 0, 0, 255, 0]).unwrap();
        let (frame, ww, (ox, oy)) = transparent(5, 2, Underlay::Image(tile));
        let rgb = |x: u32, y: u32| {
            let i = ((y * ww + x) * 4) as usize;
            [frame[i + 2], frame[i + 1], frame[i]]
        };
        assert_eq!(rgb(ox, oy), [255, 0, 0]);
        assert_eq!(rgb(ox + 1, oy), [0, 255, 0]);
        assert_eq!(rgb(ox + 2, oy + 1), [255, 0, 0]);
        assert_eq!(rgb(ox - 1, oy), [1, 2, 3], "margin");
    }

    #[test]
    fn a_large_raster_is_resampled_to_the_target_in_stored_axes() {
        let r = Raster::new(s(400, 300), Channels::Rgb, vec![90; 400 * 300 * 3]).unwrap();
        // Quarter-turned, the 400x300 image shows 300x400; in a 150x200 area it shows 150x200,
        // which is 200x150 in stored axes.
        let p = plan(s(300, 400), s(150, 200), MinSize { width: None, height: None });
        let mut frame = vec![0u8; (p.window.pixels() * 4) as usize];
        let done = render_image(
            &r,
            None,
            Orientation::Rotate90,
            p,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        assert_eq!(done.resampled, s(200, 150));
        assert!(frame.as_chunks::<4>().0.iter().all(|px| *px == [90, 90, 90, 255]));
    }

    #[test]
    fn an_unparsable_profile_is_ignored() {
        let p = plan(s(3, 2), s(100, 100), MinSize { width: None, height: None });
        let mut frame = vec![0u8; 24];
        let done = render_image(
            &raster(),
            Some(b"not a profile"),
            Orientation::Identity,
            p,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            &mut frame,
        )
        .unwrap();
        assert!(!done.colour_managed);
    }
}
