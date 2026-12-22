//! The work meters against the clock (BD-10): every class of input to the decoders Cartouche
//! wrote itself, ordinary and hostile, timed in a release build (the gate runs this file with
//! `--release`). In each, the dearest class must be within 16 times the cheapest in nanoseconds
//! per unit, and none above 4, so a unit stays about a nanosecond as the code changes.
#![expect(
    clippy::unwrap_used,
    clippy::as_conversions,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::arithmetic_side_effects,
    clippy::print_stderr,
    reason = "a test timing the decoders: built inputs, a clock, and a printed table"
)]

use cartouche_format::{Limits, Meter, Raster};
use std::time::Instant;

type Decode = fn(&[u8], Limits, &mut Meter) -> Result<Raster, cartouche_format::FormatError>;

/// What [`reference`] takes on the machine the units were measured on (the owner's i7-8650U) when
/// nothing slows it: the least of many runs, 2026-12-21.
const REFERENCE_NS: f64 = 1_620_000.0;

/// A fixed piece of work like a decoder's: a mebibyte computed a byte at a time into new memory.
/// Its time says how slow the machine is just now.
fn reference() -> f64 {
    let start = Instant::now();
    let mut x = 1u32;
    let mut out = Vec::with_capacity(1 << 20);
    for _ in 0..1 << 20 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        out.push(x as u8);
    }
    std::hint::black_box(out);
    start.elapsed().as_nanos() as f64
}

/// The best of at least five decodes, in nanoseconds per unit charged, and the units. Each is timed
/// between two runs of the reference and divided by how much slower than usual those were: a busy
/// or throttled machine twice failed the gate on code that had not changed (2026-12-21). While
/// the answer is above the ceiling it is measured again, up to 25 times: load only ever adds time,
/// so the least is the nearest to the truth, and code that is slow stays slow.
fn per_unit(decode: Decode, data: &[u8]) -> (f64, u64) {
    let (mut best, mut units) = (f64::MAX, 0);
    for sample in 0..25 {
        if sample >= 5 && best / units as f64 <= CEILING {
            break;
        }
        let mut meter = Meter::new(Limits::default());
        let before = reference();
        let start = Instant::now();
        let raster = decode(data, Limits::default(), &mut meter).unwrap();
        let took = start.elapsed().as_nanos() as f64;
        std::hint::black_box(raster);
        // The lesser of the two, so that a hiccup during one of them excuses nothing.
        let slowness = (before.min(reference()) / REFERENCE_NS).max(1.0);
        best = best.min(took / slowness);
        units = meter.spent();
    }
    (best / units as f64, units)
}

/// The most a unit may cost, in nanoseconds: it is meant to be about one.
const CEILING: f64 = 4.0;

/// Times every class; fails if one is more than 16 times another per unit, or above 4 ns.
fn hold(format: &str, decode: Decode, classes: &[(&str, Vec<u8>)]) {
    let mut rates = Vec::new();
    for (name, data) in classes {
        let (ns, units) = per_unit(decode, data);
        eprintln!("{format:4} {name:36} {units:>12} units {ns:>7.3} ns/unit");
        rates.push((ns, *name));
    }
    let cheapest = rates.iter().map(|r| r.0).fold(f64::MAX, f64::min);
    for (ns, name) in rates {
        assert!(ns <= cheapest * 16.0, "{format} {name}: {ns:.3} ns/unit, cheapest {cheapest:.3}");
        assert!(ns <= CEILING, "{format} {name}: {ns:.3} ns/unit");
    }
}

/// Bytes that look random, from a fixed seed (xorshift).
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

const SIDE: u32 = 1024;
const PIXELS: usize = (SIDE * SIDE) as usize;

fn timing_means_something() -> bool {
    // Unoptimised timing means nothing: the gate's "work meters" step runs this in release.
    !cfg!(debug_assertions)
}

#[test]
fn qoi_costs_about_the_same_per_unit_for_every_class() {
    if !timing_means_something() {
        return;
    }
    let qoi = |ops: &[u8], channels: u8| {
        let mut v = b"qoif".to_vec();
        v.extend_from_slice(&SIDE.to_be_bytes());
        v.extend_from_slice(&SIDE.to_be_bytes());
        v.extend_from_slice(&[channels, 0]);
        v.extend_from_slice(ops);
        v.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
        v
    };
    let n = noise(PIXELS * 4, 1);
    let rgb: Vec<u8> = n.chunks(3).take(PIXELS).flat_map(|c| [0xfe, c[0], c[1], c[2]]).collect();
    let rgba: Vec<u8> =
        n.chunks(4).take(PIXELS).flat_map(|c| [0xff, c[0], c[1], c[2], c[3]]).collect();
    let runs = vec![0xc0 | 0x3d; PIXELS / 62 + 1];
    let index: Vec<u8> = (0..PIXELS).map(|i| (i % 64) as u8).collect();
    let diff: Vec<u8> = n.iter().take(PIXELS).map(|b| 0x40 | (b & 0x3f)).collect();
    let luma: Vec<u8> =
        n.chunks(2).take(PIXELS).flat_map(|c| [0x80 | (c[0] & 0x3f), c[1]]).collect();
    hold(
        "qoi",
        cartouche_format_qoi::decode_metered,
        &[
            ("RGB ops (noise)", qoi(&rgb, 3)),
            ("RGBA ops (noise)", qoi(&rgba, 4)),
            ("runs of 62", qoi(&runs, 3)),
            ("index ops", qoi(&index, 4)),
            ("diff ops", qoi(&diff, 3)),
            ("luma ops", qoi(&luma, 3)),
        ],
    );
}

/// A TGA: `image_type`, `bits` per pixel, an optional colour map of `map` entries of 24 bits,
/// then `body`.
fn tga(image_type: u8, bits: u8, descriptor: u8, map: u16, body: &[u8]) -> Vec<u8> {
    let mut v = vec![0, u8::from(map > 0), image_type];
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&map.to_le_bytes());
    v.push(if map > 0 { 24 } else { 0 });
    v.extend_from_slice(&[0, 0, 0, 0]);
    v.extend_from_slice(&(SIDE as u16).to_le_bytes());
    v.extend_from_slice(&(SIDE as u16).to_le_bytes());
    v.extend_from_slice(&[bits, descriptor]);
    v.extend(noise(usize::from(map) * 3, 9));
    v.extend_from_slice(body);
    v
}

#[test]
fn tga_costs_about_the_same_per_unit_for_every_class() {
    if !timing_means_something() {
        return;
    }
    let n = noise(PIXELS * 4, 2);
    let one_pixel_packets: Vec<u8> =
        n.chunks(3).take(PIXELS).flat_map(|c| [0, c[0], c[1], c[2]]).collect();
    let long_runs: Vec<u8> = (0..PIXELS / 128).flat_map(|i| [0xff, i as u8, 2, 3]).collect();
    hold(
        "tga",
        cartouche_format_tga::decode_metered,
        &[
            ("24-bit, raw", tga(2, 24, 0, 0, &n[..PIXELS * 3])),
            ("32-bit, raw, top-down", tga(2, 32, 0x28, 0, &n[..PIXELS * 4])),
            ("16-bit, raw", tga(2, 16, 0, 0, &n[..PIXELS * 2])),
            ("8-bit grey, raw", tga(3, 8, 0, 0, &n[..PIXELS])),
            ("8-bit mapped, raw", tga(1, 8, 0, 256, &n[..PIXELS])),
            ("24-bit, one-pixel raw packets", tga(10, 24, 0, 0, &one_pixel_packets)),
            ("24-bit, runs of 128", tga(10, 24, 0, 0, &long_runs)),
        ],
    );
}

#[test]
fn pnm_costs_about_the_same_per_unit_for_every_class() {
    if !timing_means_something() {
        return;
    }
    let side = SIDE as usize;
    let head = |magic: &str, maxval: Option<u32>| {
        let mut v = format!("{magic}\n{side} {side}\n").into_bytes();
        if let Some(m) = maxval {
            v.extend_from_slice(format!("{m}\n").as_bytes());
        }
        v
    };
    let with = |mut head: Vec<u8>, body: &[u8]| {
        head.extend_from_slice(body);
        head
    };
    let n = noise(PIXELS * 6, 3);
    let ascii_rgb: Vec<u8> =
        n.iter().take(PIXELS * 3).flat_map(|b| format!("{b} ").into_bytes()).collect();
    let ascii_bits: Vec<u8> = n.iter().take(PIXELS).map(|b| b'0' + (b & 1)).collect();
    // Every sample after a comment line: the comments are most of the bytes.
    let commented: Vec<u8> = n
        .iter()
        .take(PIXELS)
        .flat_map(|b| {
            format!("{b}\n# a comment between samples, as plain PGM allows\n").into_bytes()
        })
        .collect();
    let mut pam = format!(
        "P7\nWIDTH {side}\nHEIGHT {side}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    )
    .into_bytes();
    pam.extend_from_slice(&n[..PIXELS * 4]);
    hold(
        "pnm",
        cartouche_format_pnm::decode_metered,
        &[
            ("P6 binary", with(head("P6", Some(255)), &n[..PIXELS * 3])),
            ("P6 sixteen-bit", with(head("P6", Some(65_535)), &n[..PIXELS * 6])),
            ("P5 binary", with(head("P5", Some(255)), &n[..PIXELS])),
            ("P4 packed bits", with(head("P4", None), &n[..PIXELS / 8])),
            ("P3 ASCII", with(head("P3", Some(255)), &ascii_rgb)),
            ("P1 ASCII, no separators", with(head("P1", None), &ascii_bits)),
            ("P2 ASCII, a comment per sample", with(head("P2", Some(255)), &commented)),
            ("PAM RGB_ALPHA", pam),
        ],
    );
}

/// A BMP file: a 40-byte header of `bits` and `compression`, a palette of `colours`, then `body`.
fn bmp(bits: u16, compression: u32, colours: u32, body: &[u8]) -> Vec<u8> {
    let offset = 14 + 40 + colours * 4;
    let mut v = b"BM".to_vec();
    v.extend_from_slice(&(offset + body.len() as u32).to_le_bytes());
    v.extend_from_slice(&[0, 0, 0, 0]);
    v.extend_from_slice(&offset.to_le_bytes());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&SIDE.cast_signed().to_le_bytes());
    v.extend_from_slice(&SIDE.cast_signed().to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(&compression.to_le_bytes());
    v.extend_from_slice(&[0; 12]);
    v.extend_from_slice(&colours.to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.extend(noise(colours as usize * 4, 5));
    v.extend_from_slice(body);
    v
}

#[test]
fn bmp_costs_about_the_same_per_unit_for_every_class() {
    if !timing_means_something() {
        return;
    }
    let n = noise(PIXELS * 4, 4);
    let side = SIDE as usize;
    let rle_runs: Vec<u8> = (0..side)
        .flat_map(|_| {
            let mut row: Vec<u8> = (0..side / 255).flat_map(|i| [255, i as u8]).collect();
            row.extend_from_slice(&[(side % 255) as u8, 7, 0, 0]);
            row
        })
        .collect();
    let rle_absolute: Vec<u8> = (0..side)
        .flat_map(|y| {
            let mut row = Vec::new();
            for chunk in n[y * side..(y + 1) * side].chunks(254) {
                row.extend_from_slice(&[0, chunk.len() as u8]);
                row.extend_from_slice(chunk);
            }
            row.extend_from_slice(&[0, 0]);
            row
        })
        .collect();
    let end_of_lines = [0u8, 0].repeat(side);
    hold(
        "bmp",
        cartouche_format_bmp::decode_metered,
        &[
            ("24-bit", bmp(24, 0, 0, &n[..PIXELS * 3])),
            ("32-bit", bmp(32, 0, 0, &n[..PIXELS * 4])),
            ("16-bit", bmp(16, 0, 0, &n[..PIXELS * 2])),
            ("8-bit palette", bmp(8, 0, 256, &n[..PIXELS])),
            ("4-bit palette", bmp(4, 0, 16, &n[..PIXELS / 2])),
            ("1-bit palette", bmp(1, 0, 2, &n[..PIXELS / 8])),
            ("RLE8 runs of 255", bmp(8, 1, 256, &rle_runs)),
            ("RLE8 absolute runs", bmp(8, 1, 256, &rle_absolute)),
            ("RLE8 only end-of-line codes", bmp(8, 1, 256, &end_of_lines)),
            ("RLE8 end of bitmap at once", bmp(8, 1, 256, &[0, 1])),
        ],
    );
}

/// An icon whose directory has `count` entries, every one pointing at `image`.
fn ico(count: u16, edge: u8, image: &[u8]) -> Vec<u8> {
    let offset = 6 + 16 * u32::from(count);
    let mut v = vec![0, 0, 1, 0];
    v.extend_from_slice(&count.to_le_bytes());
    for _ in 0..count {
        v.extend_from_slice(&[edge, edge, 0, 0, 1, 0, 32, 0]);
        v.extend_from_slice(&(image.len() as u32).to_le_bytes());
        v.extend_from_slice(&offset.to_le_bytes());
    }
    v.extend_from_slice(image);
    v
}

/// A DIB of `side` square at `bits`, its AND mask after the colours.
fn dib(side: u32, bits: u16, body: &[u8]) -> Vec<u8> {
    let mut v = 40u32.to_le_bytes().to_vec();
    v.extend_from_slice(&side.cast_signed().to_le_bytes());
    v.extend_from_slice(&(2 * side).cast_signed().to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(&[0; 24]);
    if bits <= 8 {
        v.extend(noise(4 << bits, 6));
    }
    v.extend_from_slice(body);
    v
}

fn ico_largest(
    data: &[u8],
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, cartouche_format::FormatError> {
    cartouche_format_ico::decode_metered(data, None, limits, meter)
}

#[test]
fn ico_costs_about_the_same_per_unit_for_every_class() {
    if !timing_means_something() {
        return;
    }
    let side = 256u32;
    let px = (side * side) as usize;
    let n = noise(px * 4 + px / 8, 7);
    let mask = &n[..px / 8];
    let opaque32: Vec<u8> = n[..px * 4].chunks(4).flat_map(|c| [c[0], c[1], c[2], 0]).collect();
    let with_mask = |colours: &[u8]| {
        let mut body = colours.to_vec();
        body.extend_from_slice(mask);
        body
    };
    // No PNG entry: since 2026-12-21 it is charged by paranoid-png, whose units its own cost
    // tests hold (stored blocks are charged about 16 times what they cost: safe, and theirs).
    // `crates/format-png` tests that its charge reaches our meter exactly.
    hold(
        "ico",
        ico_largest,
        &[
            ("32-bit with alpha", ico(1, 0, &dib(side, 32, &with_mask(&n[..px * 4])))),
            ("32-bit, no alpha: the mask", ico(1, 0, &dib(side, 32, &with_mask(&opaque32)))),
            ("24-bit and mask", ico(1, 0, &dib(side, 24, &with_mask(&n[..px * 3])))),
            ("8-bit and mask", ico(1, 0, &dib(side, 8, &with_mask(&n[..px])))),
            (
                "65 535 entries, one tiny image",
                ico(u16::MAX, 1, &dib(1, 32, &[1, 2, 3, 4, 0, 0, 0, 0])),
            ),
        ],
    );
}
