//! The conformance suite (docs/plan.md §9), run against every registered format. References come
//! from independent decoders (tools/gen-fixtures: Pillow, libpng, libjpeg-turbo).
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::as_conversions,
    reason = "test helpers fail loudly; clippy's test allowances reach only #[test] functions"
)]

use cartouche_format::{
    Channels, Format, FormatError, Limits, Meter, Orientation, Raster, Size, TOO_MUCH_WORK,
};
use cartouche_formats::{ALL, sniff};
use std::path::{Path, PathBuf};

/// Formats drawn from vectors: an intrinsic size past the limits is scaled down, not refused.
const VECTOR: &[&str] = &["svg"];

/// The minimum number of fixtures every format must have.
const FIXTURE_FLOOR: usize = 3;

struct Expect {
    name: String,
    orientation: u16,
    width: u32,
    height: u32,
    max_diff: u8,
    mean_milli: u64,
}

fn fixtures(format: &dyn Format) -> (PathBuf, Vec<Expect>) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(format.name());
    let text = std::fs::read_to_string(dir.join("expect.txt"))
        .unwrap_or_else(|e| panic!("{}: no fixtures ({e})", format.name()));
    let expects = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            Expect {
                name: f[0].to_owned(),
                orientation: f[1].parse().unwrap(),
                width: f[2].parse().unwrap(),
                height: f[3].parse().unwrap(),
                max_diff: f[4].parse().unwrap(),
                mean_milli: f[5].parse().unwrap(),
            }
        })
        .collect();
    (dir, expects)
}

/// A PAM (P7) reference: width, height, channels, pixels.
fn read_pam(path: &Path) -> (u32, u32, usize, Vec<u8>) {
    let bytes = std::fs::read(path).unwrap();
    let end = bytes.windows(7).position(|w| w == b"ENDHDR\n").unwrap() + 7;
    let head = std::str::from_utf8(&bytes[..end]).unwrap();
    let field = |k: &str| {
        head.lines().find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_owned())).unwrap()
    };
    let (w, h, d) = (
        field("WIDTH").parse().unwrap(),
        field("HEIGHT").parse().unwrap(),
        field("DEPTH").parse().unwrap(),
    );
    (w, h, d, bytes[end..].to_vec())
}

fn compare(
    name: &str,
    got: &Raster,
    reference: &(u32, u32, usize, Vec<u8>),
    max_diff: u8,
    mean_milli: u64,
) {
    let (w, h, depth, ref px) = *reference;
    assert_eq!((got.size.width(), got.size.height()), (w, h), "{name}: size");
    assert_eq!(got.channels.count(), depth, "{name}: channels");
    // What shows, not what is stored: with alpha, colour is compared premultiplied, so the
    // colour of a fully transparent pixel (undefined, and renderers differ on it) never counts.
    let visible = |p: &[u8]| -> Vec<u8> {
        if depth != 4 {
            return p.to_vec();
        }
        p.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| {
                let pre = |v: u8| u8::try_from((u16::from(v) * u16::from(a) + 127) / 255).unwrap();
                [pre(r), pre(g), pre(b), a]
            })
            .collect()
    };
    let (ours, theirs) = (visible(&got.pixels), visible(px));
    let mut worst = 0u8;
    let mut total = 0u64;
    for (a, b) in ours.iter().zip(&theirs) {
        let d = a.abs_diff(*b);
        worst = worst.max(d);
        total += u64::from(d);
    }
    let mean = total * 1000 / px.len() as u64;
    assert!(worst <= max_diff, "{name}: a channel differs by {worst} (allowed {max_diff})");
    assert!(mean <= mean_milli, "{name}: mean difference {mean}/1000 (allowed {mean_milli}/1000)");
}

#[test]
fn every_format_has_fixtures() {
    for format in ALL {
        let (_, expects) = fixtures(*format);
        assert!(
            expects.len() >= FIXTURE_FLOOR,
            "{}: {} fixtures, floor {FIXTURE_FLOOR}",
            format.name(),
            expects.len()
        );
    }
}

#[test]
fn fixtures_sniff_probe_and_decode_like_the_reference() {
    let mut decoded = 0;
    for format in ALL {
        let (dir, expects) = fixtures(*format);
        for e in expects {
            let data = std::fs::read(dir.join(&e.name)).unwrap();
            // By content, or by extension for a format with no magic (TGA).
            let extension = e.name.rsplit_once('.').map(|(_, x)| x.to_ascii_lowercase());
            let found = cartouche_formats::sniff_named(&data, extension.as_deref())
                .unwrap_or_else(|| panic!("{}: not recognised", e.name));
            assert_eq!(found.name(), format.name(), "{}: recognised as another format", e.name);
            let info = format
                .probe(&data, Limits::default())
                .unwrap_or_else(|err| panic!("{}: {err}", e.name));
            assert_eq!(
                info.orientation,
                Orientation::from_exif(e.orientation).unwrap(),
                "{}: orientation",
                e.name
            );
            // A name like half@128x96 asks for a reduced decode; otherwise the full size.
            let hint = e
                .name
                .split_once('@')
                .and_then(|(_, rest)| rest.split_once('.'))
                .and_then(|(dims, _)| dims.split_once('x'))
                .map_or(info.stored, |(w, h)| {
                    Size::new(w.parse().unwrap(), h.parse().unwrap()).unwrap()
                });
            let raster = format
                .decode(&data, &info, hint, Limits::default())
                .unwrap_or_else(|err| panic!("{}: {err}", e.name));
            assert!(
                raster.size.width() >= hint.width() && raster.size.height() >= hint.height(),
                "{}: decoded below the hint",
                e.name
            );
            let reference =
                read_pam(&dir.join(e.name.rsplit_once('.').unwrap().0.to_owned() + ".pam"));
            assert_eq!(
                (reference.0, reference.1),
                (e.width, e.height),
                "{}: expect.txt and the reference disagree",
                e.name
            );
            compare(&e.name, &raster, &reference, e.max_diff, e.mean_milli);
            decoded += 1;
        }
    }
    // TS-6: the suite must have checked something.
    assert!(decoded >= FIXTURE_FLOOR * ALL.len(), "only {decoded} fixtures decoded");
}

#[test]
fn reduced_decodes_cover_the_hint_and_never_exceed_the_image() {
    for format in ALL {
        let (dir, expects) = fixtures(*format);
        for e in expects {
            let data = std::fs::read(dir.join(&e.name)).unwrap();
            let info = format.probe(&data, Limits::default()).unwrap();
            let (w, h) = (info.stored.width(), info.stored.height());
            // Proportional hints, and extreme ones that keep only one axis (M2 review: a decoder
            // that accepts a scale when either axis covers the hint passed the proportional ones).
            let mut hints: Vec<(u32, u32)> =
                [2, 3, 4, 8, 9].iter().map(|d| ((w / d).max(1), (h / d).max(1))).collect();
            hints.extend([(w, 1), (1, h), (w, (h / 9).max(1)), ((w / 9).max(1), h)]);
            for (hw, hh) in hints {
                let hint = Size::new(hw, hh).unwrap();
                let r = format.decode(&data, &info, hint, Limits::default()).unwrap();
                assert!(
                    r.size.width() >= hint.width() && r.size.height() >= hint.height(),
                    "{} at hint {hw}x{hh} decoded {}x{}",
                    e.name,
                    r.size.width(),
                    r.size.height()
                );
                assert!(
                    r.size.width() <= info.stored.width()
                        && r.size.height() <= info.stored.height(),
                    "{} at hint {hw}x{hh}",
                    e.name
                );
                assert_eq!(r.pixels.len() as u64, r.size.pixels() * r.channels.count() as u64);
            }
        }
    }
}

#[test]
fn truncated_files_never_panic() {
    for format in ALL {
        let (dir, expects) = fixtures(*format);
        for e in expects {
            let data = std::fs::read(dir.join(&e.name)).unwrap();
            for k in 0..16 {
                let cut = &data[..data.len() * k / 16];
                if let Ok(info) = format.probe(cut, Limits::default()) {
                    // Decoding a truncated file must error or return a raster of the right size;
                    // a panic fails this test (the viewer contains one, but the suite does not).
                    if let Ok(r) = format.decode(cut, &info, info.stored, Limits::default()) {
                        assert_eq!(r.size, info.stored, "{} cut at {k}/16", e.name);
                    }
                }
            }
        }
    }
}

#[test]
fn our_decoders_charge_all_their_work_before_they_succeed() {
    // BD-10: a decode that succeeded had paid for it, so one unit less is refused, through the
    // Format interface too. The decoders Cartouche wrote; the paranoid-codecs ones test their own.
    type Decode = fn(&[u8], Limits, &mut Meter) -> Result<Raster, FormatError>;
    fn ico(data: &[u8], limits: Limits, meter: &mut Meter) -> Result<Raster, FormatError> {
        cartouche_format_ico::decode_metered(data, None, limits, meter)
    }
    let ours: [(&str, Decode); 5] = [
        ("bmp", cartouche_format_bmp::decode_metered),
        ("tga", cartouche_format_tga::decode_metered),
        ("pnm", cartouche_format_pnm::decode_metered),
        ("qoi", cartouche_format_qoi::decode_metered),
        ("ico", ico),
    ];
    for (name, decode) in ours {
        let format = *ALL.iter().find(|f| f.name() == name).unwrap();
        let (dir, expects) = fixtures(format);
        for e in expects {
            let data = std::fs::read(dir.join(&e.name)).unwrap();
            let mut meter = Meter::new(Limits::default());
            let raster = decode(&data, Limits::default(), &mut meter).unwrap();
            let spent = meter.spent();
            assert!(spent > 0, "{} charged nothing", e.name);
            let short = Limits { max_work: spent - 1, ..Limits::default() };
            assert_eq!(
                decode(&data, short, &mut Meter::new(short)).err(),
                Some(TOO_MUCH_WORK),
                "{}: unit short",
                e.name
            );
            let info = format.probe(&data, Limits::default()).unwrap();
            assert_eq!(
                format.decode(&data, &info, raster.size, short).err(),
                Some(TOO_MUCH_WORK),
                "{} through Format",
                e.name
            );
        }
    }
}

#[test]
fn rasters_are_rgb_or_rgba_of_the_stated_size() {
    for format in ALL {
        let (dir, expects) = fixtures(*format);
        for e in expects {
            let data = std::fs::read(dir.join(&e.name)).unwrap();
            let info = format.probe(&data, Limits::default()).unwrap();
            let r = format.decode(&data, &info, info.stored, Limits::default()).unwrap();
            assert!(matches!(r.channels, Channels::Rgb | Channels::Rgba));
            assert_eq!(r.size, info.stored, "{}: full decode at the stored size", e.name);
        }
    }
}

#[test]
fn oversized_dimensions_are_refused_at_probe() {
    let tiny = Limits { max_side: 32, max_pixels: 1000, max_bytes: 1 << 20, max_work: 1 << 34 };
    for format in ALL {
        let (dir, expects) = fixtures(*format);
        let data = std::fs::read(dir.join(&expects[0].name)).unwrap();
        if VECTOR.contains(&format.name()) {
            // A vector image is drawn smaller instead: its size must come back within the limits.
            let info = format.probe(&data, tiny).unwrap();
            assert!(
                tiny.check(info.stored).is_ok(),
                "{}: {:?} exceeds the limits",
                format.name(),
                info.stored
            );
            continue;
        }
        assert!(
            matches!(format.probe(&data, tiny), Err(FormatError::TooLarge { .. })),
            "{}: a 64x48 image passed a 32-pixel limit",
            format.name()
        );
    }
}

#[test]
fn lossless_jpeg_is_refused_by_name_not_shown_as_noise() {
    // A baseline fixture with its frame marker rewritten SOF0 -> SOF3 (lossless). The refusal
    // happens at the frame header, before any scan is read (M2 review: jpeg-decoder ignored DCT
    // scaling for lossless and returned native-endian 16-bit samples; paranoid-jpeg refuses it).
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jpeg");
    // grey.jpg: one component on quantisation table 0, the only one a lossless frame may name.
    let mut data = std::fs::read(dir.join("grey.jpg")).unwrap();
    let at = data.windows(2).position(|w| w == [0xff, 0xc0]).expect("a SOF0 marker");
    if let Some(b) = data.get_mut(at + 1) {
        *b = 0xc3;
    }
    // The scan header's spectral range becomes a lossless predictor: Ss 0 -> 1, Se 63 -> 0.
    let sos = data.windows(2).position(|w| w == [0xff, 0xda]).expect("a SOS marker");
    let ns = usize::from(*data.get(sos + 4).unwrap());
    let ss = sos + 5 + 2 * ns;
    data.splice(ss..ss + 2, [1, 0]);
    let format = sniff(&data).expect("still sniffs as JPEG");
    assert_eq!(
        format.probe(&data, Limits::default()).err(),
        Some(FormatError::Unsupported("arithmetic coding, lossless or hierarchical frames"))
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]
    /// Fixtures with up to 16 bytes overwritten never panic through the registry: the answer is
    /// a raster or an error (a cheap, deterministic floor under the fuzzer, tools/fuzz).
    #[test]
    fn mutated_fixtures_never_panic(
        pick in proptest::prelude::any::<proptest::sample::Index>(),
        edits in proptest::collection::vec(
            (proptest::prelude::any::<proptest::sample::Index>(), proptest::prelude::any::<u8>()),
            1..16,
        ),
    ) {
        let all: Vec<PathBuf> = ALL
            .iter()
            .flat_map(|f| {
                let (dir, expects) = fixtures(*f);
                expects.into_iter().map(move |e| dir.join(e.name))
            })
            .collect();
        let mut data = std::fs::read(pick.get(&all)).unwrap();
        for (at, byte) in edits {
            let i = at.index(data.len());
            data[i] = byte;
        }
        let small = Limits { max_side: 1024, max_pixels: 1 << 20, max_bytes: 1 << 20, max_work: 1 << 34 };
        if let Some(format) = sniff(&data)
            && let Ok(info) = format.probe(&data, small)
        {
            let _decoded = format.decode(&data, &info, info.stored, small);
        }
    }
}

#[test]
fn a_truncated_jpeg_is_refused_not_shown_part_grey() {
    // paranoid-jpeg returns what it decoded, the rest mid-grey, as libjpeg does; Cartouche shows
    // only whole images (goal 2).
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jpeg");
    for name in ["baseline-420.jpg", "progressive.jpg"] {
        let whole = std::fs::read(dir.join(name)).unwrap();
        let sos = whole.windows(2).position(|w| w == [0xff, 0xda]).expect("a SOS marker");
        // Cut halfway through the entropy-coded data.
        let data = &whole[..sos + (whole.len() - sos) / 2];
        let format = sniff(data).unwrap();
        let info = format.probe(data, Limits::default()).unwrap();
        assert_eq!(
            format.decode(data, &info, info.stored, Limits::default()).err(),
            Some(FormatError::Truncated),
            "{name} cut short"
        );
    }
}

#[test]
fn a_truncated_gif_is_refused_not_shown_part_transparent() {
    // paranoid-gif returns what it decoded, the rest transparent; Cartouche shows only whole
    // frames (goal 2), still or animated.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gif");
    for name in ["palette.gif", "interlaced.gif"] {
        let whole = std::fs::read(dir.join(name)).unwrap();
        let data = &whole[..whole.len() / 2];
        let format = sniff(data).unwrap();
        let info = format.probe(data, Limits::default()).unwrap();
        assert_eq!(
            format.decode(data, &info, info.stored, Limits::default()).err(),
            Some(FormatError::Truncated),
            "{name} cut short"
        );
    }
    // An animation cut inside its last frame plays to the cut, then fails there.
    let whole = std::fs::read(dir.join("animated.gif")).unwrap();
    let data: std::sync::Arc<[u8]> = whole[..whole.len() - 8].into();
    let format = sniff(&data).unwrap();
    let info = format.probe(&data, Limits::default()).unwrap();
    let mut animation =
        format.animation(std::sync::Arc::clone(&data), &info, Limits::default()).unwrap().unwrap();
    let mut shown = 0;
    let end = loop {
        match animation.next_frame() {
            Ok(Some(_)) => shown += 1,
            other => break other.err(),
        }
    };
    assert!(shown > 0, "frames before the cut are shown");
    assert_eq!(end, Some(FormatError::Truncated), "animated.gif cut short");
}

#[test]
fn one_pixel_thin_jpegs_decode_at_least_every_hint() {
    // A one-pixel axis meets any request, so a scale chosen by either axis is too small (M3
    // fuzzing, against jpeg-decoder): the scale must cover both.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge");
    for name in ["thin-1792x1.jpg", "tall-1x1792.jpg"] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let format = sniff(&data).unwrap();
        let info = format.probe(&data, Limits::default()).unwrap();
        let (w, h) = (info.stored.width(), info.stored.height());
        for div in [1, 2, 3, 4, 7, 8, 9, 100] {
            let hint = Size::new((w / div).max(1), (h / div).max(1)).unwrap();
            let r = format.decode(&data, &info, hint, Limits::default()).unwrap();
            assert!(
                r.size.width() >= hint.width() && r.size.height() >= hint.height(),
                "{name} at hint {}x{} decoded {}x{}",
                hint.width(),
                hint.height(),
                r.size.width(),
                r.size.height()
            );
        }
    }
}

/// Animations (plan §5, M6): every frame composed on the canvas exactly as `ImageMagick`'s
/// `-coalesce` does it, each delay after the clamp, the passes, the end of a pass, and a restart
/// that gives the first frame again. A transparent pixel's colour is not compared: it shows
/// nothing.
#[test]
fn animations_compose_every_frame_like_the_reference() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/anim");
    let list = std::fs::read_to_string(dir.join("expect.txt")).unwrap();
    // RGBA, whatever the raster's channels.
    let rgba = |r: &Raster| -> Vec<u8> {
        match r.channels {
            Channels::Rgba => r.pixels.clone(),
            Channels::Rgb => {
                r.pixels.as_chunks::<3>().0.iter().flat_map(|&[a, b, c]| [a, b, c, 255]).collect()
            }
        }
    };
    // Equal within `max` a channel; a transparent pixel's colour is not compared.
    let same = |a: &[u8], b: &[u8], max: u8| {
        a.len() == b.len()
            && a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).all(|(p, q)| {
                (p[3] == 0 && q[3] == 0) || p.iter().zip(q).all(|(x, y)| x.abs_diff(*y) <= max)
            })
    };
    let mut checked = 0;
    for line in list.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [name, frames, passes, delays, max] = fields[..] else { panic!("bad line: {line}") };
        let (frames, max): (usize, u8) = (frames.parse().unwrap(), max.parse().unwrap());
        let delays: Vec<u32> = delays.split(',').map(|d| d.parse().unwrap()).collect();
        assert_eq!(delays.len(), frames, "{name}: a delay a frame");
        let data: std::sync::Arc<[u8]> = std::fs::read(dir.join(name)).unwrap().into();
        let format = sniff(&data).unwrap();
        let info = format.probe(&data, Limits::default()).unwrap();
        let mut anim =
            format.animation(data.clone(), &info, Limits::default()).unwrap().expect("animated");
        let stem = name.rsplit_once('.').unwrap().0;
        let reference = |i: usize| read_pam(&dir.join(format!("{stem}.f{i}.pam")));
        for (i, want_delay) in delays.iter().enumerate() {
            let frame =
                anim.next_frame().unwrap().unwrap_or_else(|| panic!("{name}: frame {i} missing"));
            let (w, h, depth, px) = reference(i);
            assert_eq!(
                (frame.raster.size.width(), frame.raster.size.height(), depth),
                (w, h, 4),
                "{name} f{i}"
            );
            assert!(
                same(&rgba(&frame.raster), &px, max),
                "{name}: frame {i} differs from the reference"
            );
            assert_eq!(frame.delay_ms, *want_delay, "{name}: frame {i}'s delay");
        }
        assert!(anim.next_frame().unwrap().is_none(), "{name}: more than {frames} frames");
        let want = match passes.parse().unwrap() {
            0 => cartouche_format::Passes::Forever,
            n => cartouche_format::Passes::Times(n),
        };
        assert_eq!(anim.passes(), want, "{name}");
        anim.restart().unwrap();
        let first = anim.next_frame().unwrap().unwrap();
        assert!(same(&rgba(&first.raster), &reference(0).3, max), "{name}: a restart begins again");
        checked += 1;
    }
    assert!(checked >= 4, "only {checked} animation fixtures");
}

/// Still formats have no animation.
#[test]
fn still_formats_have_no_animation() {
    // A plain PNG and WebP, and the single-frame APNG and animated WebP containers: one frame
    // is a still image.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for name in
        ["png/rgb8.png", "webp/lossless-rgb.webp", "anim/one-frame.apng", "anim/one-frame.webp"]
    {
        let data = std::fs::read(dir.join(name)).unwrap();
        let format = sniff(&data).unwrap();
        let info = format.probe(&data, Limits::default()).unwrap();
        assert!(
            format.animation(data.into(), &info, Limits::default()).unwrap().is_none(),
            "{name}"
        );
    }
}

/// The desktop file offers exactly the MIME types the registry decodes (plan §8): one it
/// cannot open would be a lie in the file manager's "Open With", one missing a format the
/// desktop never sends here.
#[test]
fn the_desktop_file_lists_exactly_the_registered_mime_types() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/cartouche.desktop.in");
    let text = std::fs::read_to_string(path).unwrap();
    let line = text.lines().find_map(|l| l.strip_prefix("MimeType=")).expect("a MimeType line");
    let mut listed: Vec<&str> = line.split(';').filter(|m| !m.is_empty()).collect();
    listed.sort_unstable();
    let mut registered: Vec<&str> =
        ALL.iter().flat_map(|f| f.mime_types().iter().copied()).collect();
    registered.sort_unstable();
    registered.dedup();
    assert_eq!(listed, registered, "MimeType={};", registered.join(";"));
}
