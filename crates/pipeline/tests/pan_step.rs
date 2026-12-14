//! Desktop measurement (plan §4.5, M4d): one pan step's render, a 1920x1080 viewport of a 24 MP
//! raster at several zooms. Ignored: run on an idle host with
//! `cargo nextest run --release -p cartouche-pipeline --run-ignored only pan_step --no-capture`.
#![expect(
    clippy::print_stdout,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a measurement"
)]

use cartouche_format::{Channels, Orientation, PixelLayout, Raster, Size};
use cartouche_pipeline::{Backdrop, Viewport, render_view};
use std::time::Instant;

#[test]
#[ignore = "a desktop measurement, not a check"]
fn pan_step() {
    let (w, h) = (6000u32, 4000u32);
    let px: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| [(x ^ y) as u8, (x * 3) as u8, (y * 7) as u8]))
        .collect();
    let raster = Raster::new(Size::new(w, h).unwrap(), Channels::Rgb, px).unwrap();
    let window = Size::new(1920, 1080).unwrap();
    let mut frame = vec![0u8; 1920 * 1080 * 4];
    for scale in [0.35, 0.5, 0.75, 1.0, 1.5, 2.5, 4.0] {
        let image =
            Size::new((f64::from(w) * scale) as u32, (f64::from(h) * scale) as u32).unwrap();
        let mut times: Vec<f64> = (0..15)
            .map(|i| {
                // A different place each step, as a drag gives.
                let origin = (
                    -(i64::from(image.width()) - 1920) / 2 + i * 7,
                    -(i64::from(image.height()) - 1080) / 2 + i * 5,
                );
                let view = Viewport { image, origin };
                let t = Instant::now();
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
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "pan_step scale={scale:.2} min={:.1} med={:.1} max={:.1} ms",
            times[0], times[7], times[14]
        );
    }
}
