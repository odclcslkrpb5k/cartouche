//! A mip pyramid (docs/plan.md §4.5): the decoded raster and copies halved again and again, built
//! when first needed. A reduction starts from the smallest level that still covers its target,
//! so a 35% view of a 24 MP image resamples about 6 MP, not 24 (M4d measurement: 34 ms a step).

use cartouche_format::{Channels, Raster, Size};

/// The base raster and its halvings, largest first; level `i` is about 1/2^i of the base on each
/// axis (rounded up, so a level always covers what the base does).
#[derive(Debug, Clone)]
pub struct Pyramid {
    base: Raster,
    /// Each half the one before (the first, half the base), rounded up.
    halvings: Vec<Raster>,
}

/// One pixel's channels summed over a 2×2 block, with the alpha-weighted colour for RGBA.
fn average(pixels: [&[u8]; 4], channels: Channels) -> [u8; 4] {
    let sum = |c: usize| -> u32 {
        pixels
            .iter()
            .map(|p| u32::from(p.get(c).copied().unwrap_or(0)))
            .fold(0, u32::saturating_add)
    };
    // Rounded: (sum + den/2) / den.
    let div = |num: u32, den: u32| num.saturating_add(den / 2).checked_div(den).unwrap_or(0);
    let byte = |v: u32| u8::try_from(v).unwrap_or(u8::MAX);
    match channels {
        Channels::Rgb => [byte(div(sum(0), 4)), byte(div(sum(1), 4)), byte(div(sum(2), 4)), 255],
        Channels::Rgba => {
            // Colours weighted by alpha, so a transparent pixel's colour never bleeds into an
            // opaque neighbour (it is invisible, and often black or garbage).
            let alpha = sum(3);
            let weighted = |c: usize| -> u32 {
                pixels
                    .iter()
                    .map(|p| {
                        let v = u32::from(p.get(c).copied().unwrap_or(0));
                        v.saturating_mul(u32::from(p.get(3).copied().unwrap_or(0)))
                    })
                    .fold(0, u32::saturating_add)
            };
            if alpha == 0 {
                return [0; 4];
            }
            [
                byte(div(weighted(0), alpha)),
                byte(div(weighted(1), alpha)),
                byte(div(weighted(2), alpha)),
                byte(div(alpha, 4)),
            ]
        }
    }
}

/// The size of `size` halved, rounded up.
fn half(size: Size) -> Size {
    let up = |v: u32| v.saturating_add(1) / 2;
    Size::new(up(size.width()), up(size.height())).unwrap_or(size)
}

/// Pixel `x` of `row` (`n` channels a pixel), clamped to the last of `w`.
fn pixel_at(row: &[u8], x: u32, w: u32, n: usize) -> &[u8] {
    let x = usize::try_from(x.min(w.saturating_sub(1))).unwrap_or(0);
    let at = x.saturating_mul(n);
    row.get(at..at.saturating_add(n)).unwrap_or_default()
}

/// `raster` halved on both axes by a 2×2 box filter (an odd last row or column is averaged with
/// itself); `None` when it is already 1×1.
fn halve(raster: &Raster) -> Option<Raster> {
    let (w, h) = (raster.size.width(), raster.size.height());
    if w <= 1 && h <= 1 {
        return None;
    }
    let out = half(raster.size);
    let n = raster.channels.count();
    let row_len = usize::try_from(w).ok()?.checked_mul(n)?;
    let rows: Vec<&[u8]> = raster.pixels.chunks_exact(row_len).collect();
    let mut pixels = Vec::with_capacity(usize::try_from(out.pixels()).ok()?.checked_mul(n)?);
    for oy in 0..out.height() {
        let top = *rows.get(usize::try_from(oy.saturating_mul(2)).ok()?)?;
        let next = usize::try_from(oy.saturating_mul(2).saturating_add(1)).ok()?;
        let bottom = rows.get(next).copied().unwrap_or(top);
        for ox in 0..out.width() {
            let (x0, x1) = (ox.saturating_mul(2), ox.saturating_mul(2).saturating_add(1));
            let px = |row, x| pixel_at(row, x, w, n);
            let block = [px(top, x0), px(top, x1), px(bottom, x0), px(bottom, x1)];
            let avg = average(block, raster.channels);
            pixels.extend_from_slice(avg.get(..n).unwrap_or_default());
        }
    }
    Raster::new(out, raster.channels, pixels).ok()
}

/// Whether `size` is at least `target` on both axes.
fn covers(size: Size, target: Size) -> bool {
    size.width() >= target.width() && size.height() >= target.height()
}

impl Pyramid {
    /// A pyramid of `base` alone; levels are added by [`Pyramid::level_for`].
    #[must_use]
    pub fn new(base: Raster) -> Self {
        Self { base, halvings: Vec::new() }
    }

    /// The full-resolution raster.
    #[must_use]
    pub fn base(&self) -> &Raster {
        &self.base
    }

    /// The smallest level that covers `target` (stored axes) on both axes, halving further first
    /// if a smaller one would still cover it; the base when none smaller does (an enlargement).
    pub fn level_for(&mut self, target: Size) -> &Raster {
        loop {
            let last = self.halvings.last().unwrap_or(&self.base);
            if !covers(half(last.size), target) {
                break;
            }
            let Some(next) = halve(last) else { break };
            self.halvings.push(next);
        }
        self.halvings.iter().rev().find(|l| covers(l.size, target)).unwrap_or(&self.base)
    }

    /// The bytes all levels hold (for the memory budget).
    #[must_use]
    pub fn bytes(&self) -> usize {
        let halvings = self.halvings.iter().map(|l| l.pixels.len());
        halvings.fold(self.base.pixels.len(), usize::saturating_add)
    }
}

#[cfg(test)]
mod tests {
    use super::{Pyramid, halve};
    use cartouche_format::{Channels, Raster, Size};

    fn raster(w: u32, h: u32, channels: Channels, px: Vec<u8>) -> Raster {
        Raster::new(Size::new(w, h).unwrap(), channels, px).unwrap()
    }

    #[test]
    fn halving_averages_each_two_by_two_block_rounded() {
        let r = raster(2, 2, Channels::Rgb, vec![0, 10, 255, 1, 20, 255, 2, 30, 255, 3, 41, 0]);
        let h = halve(&r).unwrap();
        assert_eq!(h.size, Size::new(1, 1).unwrap());
        // (0+1+2+3)/4 = 1.5 → 2; (10+20+30+41)/4 = 25.25 → 25; (255*3)/4 = 191.25 → 191.
        assert_eq!(h.pixels, vec![2, 25, 191]);
    }

    #[test]
    fn an_odd_edge_is_averaged_with_itself_so_the_level_covers_the_base() {
        let r = raster(3, 1, Channels::Rgb, vec![10, 0, 0, 20, 0, 0, 90, 0, 0]);
        let h = halve(&r).unwrap();
        assert_eq!(h.size, Size::new(2, 1).unwrap());
        assert_eq!(h.pixels, vec![15, 0, 0, 90, 0, 0]);
        assert!(halve(&raster(1, 1, Channels::Rgb, vec![1, 2, 3])).is_none());
    }

    #[test]
    fn a_transparent_pixels_colour_never_bleeds() {
        // One opaque red pixel and three transparent "black" ones: the colour stays pure red,
        // the alpha a quarter.
        let px = vec![255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let h = halve(&raster(2, 2, Channels::Rgba, px)).unwrap();
        assert_eq!(h.pixels, vec![255, 0, 0, 64]);
        // Fully transparent: no colour at all, whatever the invisible pixels held.
        let clear = halve(&raster(2, 2, Channels::Rgba, [9, 9, 9, 0].repeat(4))).unwrap();
        assert_eq!(clear.pixels, vec![0, 0, 0, 0]);
    }

    #[test]
    fn the_level_chosen_is_the_smallest_that_covers_and_never_smaller() {
        let base = raster(100, 60, Channels::Rgb, vec![7; 100 * 60 * 3]);
        let mut p = Pyramid::new(base);
        assert_eq!(p.level_for(Size::new(30, 10).unwrap()).size, Size::new(50, 30).unwrap());
        assert_eq!(p.level_for(Size::new(20, 15).unwrap()).size, Size::new(25, 15).unwrap());
        assert_eq!(
            p.level_for(Size::new(26, 15).unwrap()).size,
            Size::new(50, 30).unwrap(),
            "25 < 26"
        );
        assert_eq!(p.level_for(Size::new(100, 60).unwrap()).size, Size::new(100, 60).unwrap());
        assert_eq!(
            p.level_for(Size::new(400, 60).unwrap()).size,
            Size::new(100, 60).unwrap(),
            "an enlargement uses the base"
        );
        assert_eq!(p.base().size, Size::new(100, 60).unwrap());
        assert_eq!(p.bytes(), (100 * 60 + 50 * 30 + 25 * 15) * 3);
    }
}

#[cfg(test)]
mod pan_step {
    use crate::{Backdrop, Pyramid, Viewport, render_view, stored_target};
    use cartouche_format::{Channels, Orientation, PixelLayout, Raster, Size};
    use std::time::Instant;

    fn median(mut v: Vec<f64>) -> f64 {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
    }

    /// Desktop measurement (plan §4.5, M4d and M5a): one pan step's render, a 1920x1080 viewport
    /// of a 24 MP raster at several zooms, from the full raster and from the pyramid's level,
    /// interleaved so both see the same host. Run on an idle host with
    /// `cargo nextest run --release -p cartouche-pipeline --run-ignored only pan_step --no-capture`.
    #[test]
    #[ignore = "a desktop measurement, not a check"]
    #[expect(
        clippy::print_stdout,
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a measurement"
    )]
    fn pan_step() {
        let (w, h) = (6000u32, 4000u32);
        let px: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| [(x ^ y) as u8, (x * 3) as u8, (y * 7) as u8]))
            .collect();
        let mut pyramid =
            Pyramid::new(Raster::new(Size::new(w, h).unwrap(), Channels::Rgb, px).unwrap());
        let window = Size::new(1920, 1080).unwrap();
        let mut frame = vec![0u8; 1920 * 1080 * 4];
        for scale in [0.2, 0.35, 0.5, 0.75, 1.0, 1.5, 2.5, 4.0] {
            let image =
                Size::new((f64::from(w) * scale) as u32, (f64::from(h) * scale) as u32).unwrap();
            // Building the levels is once per image, not per step: done before timing.
            let level_size = pyramid.level_for(stored_target(image, Orientation::Identity)).size;
            let (mut from_base, mut from_level) = (Vec::new(), Vec::new());
            for i in 0..15 {
                // A different place each step, as a drag gives.
                let origin = (
                    -(i64::from(image.width()) - 1920).max(0) / 2 + i * 7,
                    -(i64::from(image.height()) - 1080).max(0) / 2 + i * 5,
                );
                let view = Viewport { image, origin };
                for (use_level, times) in [(false, &mut from_base), (true, &mut from_level)] {
                    let raster = if use_level { pyramid.level_for(image) } else { pyramid.base() };
                    let t = Instant::now();
                    render_view(
                        raster,
                        None,
                        Orientation::Identity,
                        window,
                        view,
                        PixelLayout::Bgrx,
                        &Backdrop::default(),
                        &mut frame,
                    )
                    .unwrap();
                    times.push(t.elapsed().as_secs_f64() * 1000.0);
                }
            }
            println!(
                "pan_step scale={scale:.2} base={:.1} ms level({}x{})={:.1} ms",
                median(from_base),
                level_size.width(),
                level_size.height(),
                median(from_level)
            );
        }
    }
}
