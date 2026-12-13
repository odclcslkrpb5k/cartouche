//! Peak memory of a decode against its pixel count (docs/plan.md §5): third-party decoders
//! don't all honour the limits they are given, so what they actually use is measured.
//!
//! Measured as the process's peak resident memory (`VmHWM`), reset just before the decode by
//! writing `5` to `/proc/self/clear_refs`. That needs no `unsafe` (a counting allocator would be
//! a second exception, tools/check-structure §4). nextest runs each test in its own process, so
//! no other test's memory is counted. Resident memory counts only touched pages; every decoder
//! here fills the buffers it allocates, so that is what it uses.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail loudly; clippy's test allowances reach only #[test] functions"
)]

use cartouche_format::Limits;
use std::path::Path;

// Ceilings in bytes per output pixel, from measurements on the 12 MP fixtures (2026-12-13), with
// about a byte of headroom. The output raster alone is 3 bytes a pixel.

/// Slack for the allocator, the test harness and the file itself (all well under this).
const SLACK: u64 = 8 << 20;

fn peak_resident_bytes() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().strip_suffix("kB"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap();
    kib * 1024
}

fn reset_peak() {
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
}

/// The decode's peak above the resident memory before it, less [`SLACK`], in bytes per output
/// pixel (rounded up). The fixture is read before the reset.
fn peak_per_pixel(name: &str) -> u64 {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/large").join(name);
    let data = std::fs::read(path).unwrap();
    let format = cartouche_formats::sniff(&data).unwrap();
    let info = format.probe(&data, Limits::default()).unwrap();
    reset_peak();
    let before = peak_resident_bytes();
    let raster = format.decode(&data, &info, info.stored, Limits::default()).unwrap();
    let used = peak_resident_bytes().saturating_sub(before);
    let pixels = raster.size.pixels();
    assert_eq!(pixels, info.stored.pixels(), "{name} decoded at full size");
    used.saturating_sub(SLACK).div_ceil(pixels)
}

#[test]
fn png_decode_peak_stays_within_its_ceiling() {
    // Measured 3.0: the raster, decoded in place.
    let per = peak_per_pixel("large.png");
    assert!(per <= 4, "{per} bytes a pixel");
}

#[test]
fn baseline_jpeg_decode_peak_stays_within_its_ceiling() {
    // Measured 4.5: the raster and the colour planes.
    let per = peak_per_pixel("large.jpg");
    assert!(per <= 6, "{per} bytes a pixel");
}

#[test]
fn progressive_jpeg_decode_peak_stays_within_its_ceiling() {
    // Measured 7.5: the coefficient planes as well.
    let per = peak_per_pixel("large-progressive.jpg");
    assert!(per <= 9, "{per} bytes a pixel");
}

#[test]
fn a_24_mp_png_decodes_within_its_ceiling() {
    // 6000x4000, 72 MB decoded: the ceiling holds at twice the size of the 12 MP fixtures.
    let per = peak_per_pixel("huge.png");
    assert!(per <= 4, "{per} bytes a pixel");
}
