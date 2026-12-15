//! Property tests (TS-16) for the size planner (docs/plan.md §9).

use cartouche_format::Size;
use cartouche_pipeline::{MinSize, fit, plan};
use proptest::prelude::*;

proptest! {
    #[test]
    fn fit_stays_inside_never_upscales_and_keeps_aspect(
        w in 1u32..60_000, h in 1u32..60_000, bw in 1u32..8_000, bh in 1u32..8_000,
    ) {
        let image = Size::new(w, h).unwrap();
        let bound = Size::new(bw, bh).unwrap();
        let got = fit(image, bound);
        prop_assert!(got.width() <= bw.max(1) && got.height() <= bh.max(1));
        prop_assert!(got.width() <= w && got.height() <= h);
        if w <= bw && h <= bh {
            prop_assert_eq!(got, image);
        } else {
            // One side touches the bound.
            prop_assert!(got.width() == bw || got.height() == bh);
            // The other is the exact scaled length rounded to the nearest pixel (or 1).
            let (gw, gh) = (u128::from(got.width()), u128::from(got.height()));
            let (w, h) = (u128::from(w), u128::from(h));
            // The side the image is scaled to is the binding one, w/bw against h/bh: not
            // whichever touches, since both can (16662x51520 in 2037x6297 has the height bind
            // and its width round to exactly 2037).
            if w * u128::from(bh) >= h * u128::from(bw) {
                let exact2 = 2 * h * gw; // twice the exact height, times w
                let err = (2 * gh * w).abs_diff(exact2);
                prop_assert!(gh == 1 || err <= w, "height {gh} for {w}x{h} at width {gw}");
            } else {
                let exact2 = 2 * w * gh;
                let err = (2 * gw * h).abs_diff(exact2);
                prop_assert!(gw == 1 || err <= h, "width {gw} for {w}x{h} at height {gh}");
            }
        }
    }

    #[test]
    fn the_window_holds_the_image_and_respects_floor_and_screen(
        w in 1u32..10_000, h in 1u32..10_000, aw in 1u32..4_000, ah in 1u32..4_000,
        mw in proptest::option::of(0u32..600), mh in proptest::option::of(0u32..600),
    ) {
        let p = plan(Size::new(w, h).unwrap(), Size::new(aw, ah).unwrap(),
            MinSize { width: mw, height: mh });
        prop_assert!(p.window.width() >= p.image.width());
        prop_assert!(p.window.height() >= p.image.height());
        prop_assert!(p.window.width() <= aw && p.window.height() <= ah);
        prop_assert!(p.window.width() >= mw.unwrap_or(0).min(aw));
        prop_assert!(p.window.height() >= mh.unwrap_or(0).min(ah));
    }
}

proptest! {
    /// The decode hint in stored axes (docs/plan.md §4.3): the stored raster at that size, turned
    /// by its orientation, is the shown target; and fitting the stored image to it agrees with
    /// fitting the shown image to the window.
    #[test]
    fn the_stored_target_turned_is_the_shown_target(
        w in 1u32..60_000, h in 1u32..60_000, bw in 1u32..8_000, bh in 1u32..8_000, o in 0usize..8,
    ) {
        use cartouche_format::Orientation;
        use cartouche_pipeline::stored_target;
        let o = Orientation::ALL[o];
        let stored = Size::new(w, h).unwrap();
        let shown_target = fit(o.display_size(stored), Size::new(bw, bh).unwrap());
        let hint = stored_target(shown_target, o);
        prop_assert_eq!(o.display_size(hint), shown_target);
        prop_assert!(hint.width() <= w && hint.height() <= h, "never larger than stored");
    }
}
