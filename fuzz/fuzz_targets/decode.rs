//! Every registered format through its adapter (docs/plan.md §9): sniff, probe with tight limits,
//! then decode at the stored size and at a reduced hint. Beyond "no panic", it asserts what the
//! interface promises: a decoded raster is never below its hint unless the image is, and never
//! above the image. An animation is played for up to 64 frames, twice: every frame is the
//! canvas's size (AVIF's may be stored in others), and a restart plays again.
#![no_main]

use cartouche_format::{Limits, Size};
use libfuzzer_sys::fuzz_target;

/// Tight enough that the fuzzer explores logic, not allocation (the default allows 200 MP).
const LIMITS: Limits =
    Limits { max_side: 4096, max_pixels: 4_000_000, max_bytes: 1 << 20, max_work: 1 << 30 };

fuzz_target!(|data: &[u8]| {
    // By content; failing that, as a TGA (the one format known only by extension), so the
    // fuzzer reaches every decoder.
    let Some(format) = cartouche_formats::sniff_named(data, Some("tga")) else { return };
    let Ok(info) = format.probe(data, LIMITS) else { return };
    for hint in [
        info.stored,
        Size::new(info.stored.width().div_ceil(3), info.stored.height().div_ceil(3))
            .unwrap_or(info.stored),
    ] {
        if let Ok(raster) = format.decode(data, &info, hint, LIMITS) {
            assert!(
                raster.size.width() <= info.stored.width()
                    && raster.size.height() <= info.stored.height()
            );
            // (Of an AVIF in layers that is not whole, a smaller one may be all there is; and the first
            // frame of a film may be stored smaller than the film is shown.)
            if format.name() != "avif" {
                assert!(raster.size.width() >= hint.width().min(info.stored.width()));
                assert!(raster.size.height() >= hint.height().min(info.stored.height()));
            }
        }
    }
    let Ok(Some(mut anim)) = format.animation(data.into(), &info, LIMITS) else { return };
    for _pass in 0..2 {
        for _ in 0..64 {
            match anim.next_frame() {
                // (AV1 may store some frames smaller than others.)
                Ok(Some(frame)) => {
                    assert!(frame.raster.size == info.stored || format.name() == "avif");
                }
                Ok(None) | Err(_) => break,
            }
        }
        if anim.restart().is_err() {
            break;
        }
    }
});
