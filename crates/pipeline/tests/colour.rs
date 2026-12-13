//! Colour management against an independent engine (docs/plan.md §4.3, §9): a PNG carrying a
//! generated Adobe-RGB-primaries profile, rendered through the pipeline (moxcms), against the same
//! pixels converted to sRGB by lcms2 (tools/gen-fixtures, through Pillow's `ImageCms`).
//! Measured 2026-12-12: max 1, mean 0.016 apart; the tolerance sits just above.
#![expect(
    clippy::unwrap_used,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test helpers fail loudly; clippy's test allowances reach only #[test] functions"
)]

use cartouche_format::{Format, Limits, PixelLayout};
use cartouche_pipeline::{Backdrop, MinSize, plan, render_image};
use std::path::Path;

fn fixture(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/colour");
    std::fs::read(dir.join(name)).unwrap()
}

#[test]
fn an_embedded_profile_is_converted_like_lcms2_does() {
    let png = fixture("adobe-like.png");
    let format = cartouche_format_png::Png;
    let info = format.probe(&png, Limits::default()).unwrap();
    assert!(info.icc.is_some(), "the fixture carries its profile");
    let raster = format.decode(&png, &info, info.stored, Limits::default()).unwrap();
    let p = plan(info.stored, info.stored, MinSize { width: None, height: None });
    let mut frame = vec![0u8; (p.window.pixels() * 4) as usize];
    let done = render_image(
        &raster,
        info.icc.as_deref(),
        info.orientation,
        p,
        PixelLayout::Bgrx,
        &Backdrop::default(),
        &mut frame,
    )
    .unwrap();
    assert!(done.colour_managed);

    let pam = fixture("adobe-like.pam");
    let start = pam.windows(7).position(|w| w == b"ENDHDR\n").unwrap() + 7;
    let reference = &pam[start..];
    let (mut worst, mut total, mut changed) = (0u8, 0u64, 0usize);
    for (px, (bgrx, rgb)) in
        frame.as_chunks::<4>().0.iter().zip(reference.as_chunks::<3>().0).enumerate()
    {
        let ours = [bgrx[2], bgrx[1], bgrx[0]];
        for c in 0..3 {
            let d = ours[c].abs_diff(rgb[c]);
            worst = worst.max(d);
            total += u64::from(d);
        }
        if ours != [raster.pixels[px * 3], raster.pixels[px * 3 + 1], raster.pixels[px * 3 + 2]] {
            changed += 1;
        }
    }
    let mean_milli = total * 1000 / reference.len() as u64;
    // The conversion must actually change the pixels, or this test would pass on a no-op.
    // frame.len() is bytes (4 per pixel): an eighth of the pixels must change.
    assert!(
        changed > frame.len() / 4 / 8,
        "only {changed} pixels changed: was the profile applied?"
    );
    assert!(
        worst <= 2 && mean_milli <= 100,
        "moxcms against lcms2: max {worst}, mean {mean_milli}/1000"
    );
}

#[test]
fn an_srgb_profile_is_skipped_and_leaves_pixels_as_they_are() {
    // moxcms's own sRGB profile, encoded: the conversion would be the identity, so the probe
    // skips it (docs/plan.md §4.3); a non-sRGB profile is still converted (the test above).
    let srgb = moxcms::ColorProfile::new_srgb().encode().unwrap();
    let png = fixture("adobe-like.png");
    let format = cartouche_format_png::Png;
    let info = format.probe(&png, Limits::default()).unwrap();
    let raster = format.decode(&png, &info, info.stored, Limits::default()).unwrap();
    let p = plan(info.stored, info.stored, MinSize { width: None, height: None });
    let mut with = vec![0u8; (p.window.pixels() * 4) as usize];
    let mut without = with.clone();
    let render = |icc: Option<&[u8]>, frame: &mut [u8]| {
        render_image(
            &raster,
            icc,
            info.orientation,
            p,
            PixelLayout::Bgrx,
            &Backdrop::default(),
            frame,
        )
        .unwrap()
    };
    assert!(!render(Some(&srgb), &mut with).colour_managed, "an sRGB profile is skipped");
    render(None, &mut without);
    assert_eq!(with, without);
}
