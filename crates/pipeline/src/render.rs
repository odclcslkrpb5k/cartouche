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
    let expected = frame_len(plan).unwrap_or(usize::MAX);
    if frame.len() != expected {
        return Err(RenderError::Frame(FrameSizeMismatch { expected, actual: frame.len() }));
    }
    let target = stored_target(plan.image, orientation);
    let start = std::time::Instant::now();
    let resampled_pixels = resample(raster, target)?;
    let resampled = micros_since(start);
    let start = std::time::Instant::now();
    let converted = icc.and_then(|profile| to_srgb(profile, raster.channels, &resampled_pixels));
    let colour_managed = converted.is_some();
    let pixels: &[u8] = converted.as_deref().unwrap_or(&resampled_pixels);
    let coloured = micros_since(start);
    let start = std::time::Instant::now();
    write(pixels, raster.channels, target, orientation, plan, layout, backdrop, frame);
    let written = micros_since(start);
    Ok(Rendered { resampled: target, colour_managed, micros: [resampled, coloured, written] })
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

/// The raster's pixels at `target`: borrowed when it is already that size (M2 review: they were
/// copied), resampled otherwise.
fn resample(raster: &Raster, target: Size) -> Result<std::borrow::Cow<'_, [u8]>, RenderError> {
    if raster.size == target {
        return Ok(std::borrow::Cow::Borrowed(&raster.pixels));
    }
    let kind = match raster.channels {
        Channels::Rgb => PixelType::U8x3,
        Channels::Rgba => PixelType::U8x4,
    };
    let src = ImageRef::new(raster.size.width(), raster.size.height(), &raster.pixels, kind)
        .map_err(|_e| RenderError::Resample)?;
    let mut dst = Image::new(target.width(), target.height(), kind);
    // Lanczos3 for reductions; alpha is premultiplied for the filter and divided out after
    // (fast_image_resize's default for 4-channel images), so edges get no dark fringe.
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    Resizer::new().resize(&src, &mut dst, &options).map_err(|_e| RenderError::Resample)?;
    Ok(std::borrow::Cow::Owned(dst.into_vec()))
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
    plan: Plan,
    layout: PixelLayout,
    backdrop: &Backdrop,
    frame: &mut [u8],
) {
    let [back_r, back_g, back_b] = backdrop.margin;
    let back = layout.encode(back_r, back_g, back_b);
    let (frame_px, _rest) = frame.as_chunks_mut::<4>();
    let (ww, wh) = (plan.window.width(), plan.window.height());
    let shown = orientation.display_size(stored);
    let (ox, oy) = (ww.saturating_sub(shown.width()) / 2, wh.saturating_sub(shown.height()) / 2);
    let window_w = usize::try_from(ww).unwrap_or(usize::MAX);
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
                    // The underlay at this pixel's place in the shown image (frame index back to
                    // coordinates; only for pixels that are not fully opaque).
                    let place = usize::try_from(at).ok().and_then(|i| {
                        let fx = u32::try_from(i.checked_rem(window_w)?).ok()?;
                        let fy = u32::try_from(i.checked_div(window_w)?).ok()?;
                        Some((fx.checked_sub(ox)?, fy.checked_sub(oy)?))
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
