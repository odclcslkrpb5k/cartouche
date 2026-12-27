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

use cartouche_format::{Extent, Limits};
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
    // VmHWM is the process's: under `cargo test` every test here shares one process, and read
    // that way a decode measured 22-31 bytes a pixel where the truth was 3-7 (Rust appendix,
    // peak memory). Refused rather than misread.
    assert_eq!(
        std::env::var("NEXTEST_EXECUTION_MODE").as_deref(),
        Ok("process-per-test"),
        "peak-memory tests need a process each: run them with cargo nextest"
    );
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
}

/// The decode's peak above the resident memory before it, less [`SLACK`], in bytes per output
/// pixel (rounded up). The fixture is read before the reset.
fn peak_per_pixel(name: &str) -> u64 {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/large").join(name);
    peak_of(name, &std::fs::read(path).unwrap())
}

/// As [`peak_per_pixel`], for bytes made in the test (raw formats too large to commit).
fn peak_of(name: &str, data: &[u8]) -> u64 {
    let extension = name.rsplit_once('.').map(|(_, x)| x);
    let format = cartouche_formats::sniff_named(data, extension).unwrap();
    let info = format.probe(data, Limits::default()).unwrap();
    reset_peak();
    let before = peak_resident_bytes();
    let raster = format.decode(data, &info, info.stored, Limits::default()).unwrap();
    let used = peak_resident_bytes().saturating_sub(before);
    let pixels = raster.size.pixels();
    assert_eq!(pixels, info.stored.pixels(), "{name} decoded at full size");
    let per = used.saturating_sub(SLACK).div_ceil(pixels);
    let said = u64::from(format.peak_bytes_a_pixel(false));
    assert!(per <= said, "{name}: {per} bytes a pixel, and the viewer budgets {said}");
    per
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

/// A 4000x3000 grey gradient as raw rows: (y * 255 / 2999) repeated `channels` times a pixel.
fn gradient_rows(channels: usize, row_pad: usize, bottom_up: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((4000 * channels + row_pad) * 3000);
    for i in 0..3000u32 {
        let y = if bottom_up { 2999 - i } else { i };
        let v = u8::try_from(y * 255 / 2999).unwrap();
        out.extend(std::iter::repeat_n(v, 4000 * channels));
        out.extend(std::iter::repeat_n(0, row_pad));
    }
    out
}

#[test]
fn qoi_decode_peak_stays_within_its_ceiling() {
    let per = peak_per_pixel("large.qoi");
    // Measured 3: the output raster alone (after streaming, M3).
    assert!(per <= 4, "{per} bytes a pixel");
}

#[test]
fn tga_decode_peak_stays_within_its_ceiling() {
    let per = peak_per_pixel("large.tga");
    // Measured 3: the output raster alone (after streaming, M3).
    assert!(per <= 4, "{per} bytes a pixel");
}

#[test]
fn ppm_decode_peak_stays_within_its_ceiling() {
    let mut data = b"P6\n4000 3000\n255\n".to_vec();
    data.extend(gradient_rows(3, 0, false));
    let per = peak_of("large.ppm", &data);
    // Measured 3: the output raster alone (after streaming, M3).
    assert!(per <= 4, "{per} bytes a pixel");
}

#[test]
fn bmp_decode_peak_stays_within_its_ceiling() {
    let raster = gradient_rows(3, 0, true); // 4000 * 3 bytes a row: already a multiple of 4
    let mut data = b"BM".to_vec();
    data.extend_from_slice(&(54 + u32::try_from(raster.len()).unwrap()).to_le_bytes());
    data.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
    data.extend_from_slice(&4000i32.to_le_bytes());
    data.extend_from_slice(&3000i32.to_le_bytes());
    data.extend_from_slice(&[1, 0, 24, 0]);
    data.extend_from_slice(&[0; 24]);
    data.extend(raster);
    let per = peak_of("large.bmp", &data);
    // Measured 3: the output raster alone (after streaming, M3).
    assert!(per <= 4, "{per} bytes a pixel");
}

#[test]
fn gif_decode_peak_stays_within_its_ceiling() {
    // Measured 4: the canvas as RGBA, decoded into directly (it was 11 before) (M3).
    let per = peak_per_pixel("large.gif");
    assert!(per <= 5, "{per} bytes a pixel");
}

#[test]
fn webp_decode_peak_stays_within_its_ceiling() {
    // Measured 4: its RGB or RGBA buffer plus its own working rows (M3).
    let per = peak_per_pixel("large.webp");
    assert!(per <= 5, "{per} bytes a pixel");
}

#[test]
fn tiff_decode_peak_stays_within_its_ceiling() {
    // Measured 3: the 8-bit RGB the crate decodes into, used as the raster itself (M3).
    let per = peak_per_pixel("large.tif");
    assert!(per <= 4, "{per} bytes a pixel");
}

#[test]
fn psd_decode_peak_stays_within_its_ceiling() {
    // 4000x3000 RGB, one plane after the other, not packed: planes, then the raster made of them.
    let mut psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
    psd.extend(3000_u32.to_be_bytes());
    psd.extend(4000_u32.to_be_bytes());
    psd.extend(b"\0\x08\0\x03\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    psd.extend((0..36_000_000_u32).map(|i| i.to_le_bytes()[1]));
    let per = peak_of("large.psd", &psd);
    assert!(per <= 7, "{per} bytes a pixel");
}

#[test]
fn avif_decode_peak_stays_within_its_ceiling() {
    // Measured 17 (2026-12-25), transparent and in 4:4:4: the frames as AV1 has them, 16 bits a sample,
    // and the raster. Ordinary photos (4:2:0) take 8, and took 6 before their tiles were read at once.
    let per = peak_per_pixel("large.avif");
    assert!(per <= 18, "{per} bytes a pixel");
}

#[cfg(feature = "heic")]
#[test]
fn heic_decode_peak_stays_within_its_ceiling() {
    let per = peak_per_pixel("large.heic");
    assert!(per <= 18, "{per} bytes a pixel");
}

#[cfg(feature = "heic")]
#[test]
fn heic_layers_decode_peak_stays_within_its_ceiling() {
    // Measured 19 to 22 on two threads and more (2026-12-27; 20 on one): what they are laid on, and one of them at a time.
    let per = peak_per_pixel("large-layers.heic");
    assert!(per <= 22, "{per} bytes a pixel");
}

/// What a film of three frames takes in all by the end of each, in bytes a pixel, and what is budgeted for it.
fn film_peaks(name: &str) -> (Vec<u64>, u64) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/large").join(name);
    let data: std::sync::Arc<[u8]> = std::fs::read(path).unwrap().into();
    let format = cartouche_formats::sniff_named(&data, None).unwrap();
    let info = format.probe(&data, Limits::default()).unwrap();
    let mut film = format.animation(data, &info, Limits::default()).unwrap().unwrap();
    let mut peaks = Vec::new();
    reset_peak();
    let before = peak_resident_bytes();
    while film.next_frame().unwrap().is_some() {
        let used = peak_resident_bytes().saturating_sub(before);
        peaks.push(used.saturating_sub(SLACK).div_ceil(info.stored.pixels()));
    }
    assert_eq!(peaks.len(), 3);
    (peaks, format.peak_bytes_a_pixel(true).into())
}

#[test]
fn a_film_of_avif_takes_no_more_than_the_viewer_budgets() {
    // Drawn ahead it is only the first frame. Later ones are made of up to eight that are held.
    // Measured up to 26, 37 and 46 on four threads (2026-12-25), transparent and in 4:4:4; on one 22, 32 and 40.
    let (peaks, said) = film_peaks("large-film.avif");
    assert!(peaks[0] <= said && peaks[2] <= 49, "{peaks:?} bytes a pixel, and {said} budgeted");
}

#[cfg(feature = "heic")]
#[test]
fn a_film_of_heic_takes_no_more_than_the_viewer_budgets() {
    // Measured up to 18, 26 and 26 (2026-12-27), transparent and in 4:4:4; on one thread 18, 24 and 25.
    let (peaks, said) = film_peaks("large-film.heic");
    assert!(peaks[0] <= said && peaks[2] <= 27, "{peaks:?} bytes a pixel, and {said} budgeted");
}

#[test]
fn jxl_decode_peak_stays_within_its_ceiling() {
    // Measured 28 (2026-12-24), transparent and with noise; 15 to 17 for ordinary photos.
    let per = peak_per_pixel("large.jxl");
    assert!(per <= 30, "{per} bytes a pixel");
}

#[test]
fn xcf_decode_peak_stays_within_its_ceiling() {
    // 4000x3000, of no layers: the picture is made in the raster itself, a band at a time.
    let mut xcf = b"gimp xcf file\0".to_vec();
    xcf.extend(4000_u32.to_be_bytes());
    xcf.extend(3000_u32.to_be_bytes());
    xcf.extend([0; 20]);
    let per = peak_of("large.xcf", &xcf);
    assert!(per <= 5, "{per} bytes a pixel");
}

#[test]
fn svg_render_peak_stays_within_its_ceiling() {
    // 4000x3000 drawn at full size: the pixmap is the raster (demultiplied in place).
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='4000' height='3000'>\
        <rect width='4000' height='3000' fill='#336699'/>\
        <circle cx='2000' cy='1500' r='1200' fill='#ffcc00' fill-opacity='0.5'/></svg>";
    // Measured 4 (M3; and with paranoid-svg, 2026-12-22).
    let per = peak_of("large.svg", svg);
    assert!(per <= 5, "{per} bytes a pixel");
}

#[test]
fn a_short_file_claiming_a_large_image_costs_no_more_than_that_image() {
    // BD-10: a few bytes claiming 3000 by 3000 pixels give what they
    // hold, marked as damaged, in the one buffer of such an image: 3 bytes a pixel. (Refused before 2026-12-23; half a picture is better than none.)
    let side: u32 = 3000;
    let mut bmp = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
    bmp.extend_from_slice(&side.to_le_bytes());
    bmp.extend_from_slice(&side.to_le_bytes());
    bmp.extend_from_slice(&[1, 0, 24, 0]);
    bmp.extend_from_slice(&[0; 24]);
    bmp.extend_from_slice(&[9; 64]);
    let tga = |image_type: u8| {
        let mut v = vec![0, 0, image_type, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        v.extend_from_slice(&u16::try_from(side).unwrap().to_le_bytes());
        v.extend_from_slice(&u16::try_from(side).unwrap().to_le_bytes());
        v.extend_from_slice(&[24, 0]);
        v.extend_from_slice(&[0xff, 1, 2, 3, 0xff, 1, 2, 3]);
        v
    };
    let mut pnm = format!("P6\n{side} {side}\n255\n").into_bytes();
    pnm.extend_from_slice(&[9; 64]);
    let mut qoi = b"qoif".to_vec();
    qoi.extend_from_slice(&side.to_be_bytes());
    qoi.extend_from_slice(&side.to_be_bytes());
    qoi.extend_from_slice(&[3, 0]);
    qoi.extend_from_slice(&[0xfe, 1, 2, 3]);
    qoi.extend_from_slice(&[0xfd; 64]);
    for (name, data) in [
        ("short.bmp", bmp),
        ("short-raw.tga", tga(2)),
        ("short-rle.tga", tga(10)),
        ("short.pnm", pnm),
        ("short.qoi", qoi),
    ] {
        let extension = name.rsplit_once('.').map(|(_, x)| x);
        let format = cartouche_formats::sniff_named(&data, extension).unwrap();
        let info = format.probe(&data, Limits::default()).unwrap();
        reset_peak();
        let before = peak_resident_bytes();
        let result = format.decode(&data, &info, info.stored, Limits::default());
        let used = peak_resident_bytes().saturating_sub(before);
        assert!(result.is_ok_and(|r| r.extent == Extent::Damaged), "{name}");
        assert!(used < u64::from(side).pow(2) * 3 + SLACK, "{name}: {used} bytes");
    }
}
