//! SVG and SVGZ (docs/plan.md §5), parsed by `usvg` and drawn by `resvg` (tiny-skia).
//!
//! A vector image is drawn at the size it will show: `decode` renders at the hint, never above
//! the intrinsic size the probe reported (fit never upscales). An intrinsic size beyond the
//! limits is scaled down to fit them, not refused: an SVG can always be drawn smaller.
//!
//! SVGZ is inflated here, with a cap, before usvg sees it (usvg's own inflate has none). Text is
//! drawn with the system's fonts (owner, 2026-12-13), loaded once per helper process and only
//! when an SVG's text needs a font, in `decode`: the probe parses without fonts, since the
//! size never depends on them, so the font scan overlaps the window manager's map. Not drawn:
//! embedded raster images (they would bring a second copy of every raster decoder). External
//! files are never read. Reads outside data, so it carries the no-panic lint block (docs/plan.md §7).
#![deny(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::string_slice,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

use cartouche_format::{
    Channels, Format, FormatError, ImageInfo, Limits, Magic, Orientation, Raster, Size,
};
use resvg::{tiny_skia, usvg};
use std::io::Read as _;

#[derive(Debug)]
pub struct Svg;

// gzip's two magic bytes (RFC 1952, 2.3.1): an SVGZ file.
const GZIP: &[u8] = &[0x1f, 0x8b];
/// The most an SVGZ may inflate to.
const MAX_INFLATED: u64 = 64 << 20;
/// How far into the file the root element must start.
const SNIFF_WINDOW: usize = 4096;

/// The text of an SVG, inflated first if it is SVGZ; at most `cap` bytes of it.
fn text(data: &[u8], cap: u64) -> Result<Vec<u8>, FormatError> {
    if !data.starts_with(GZIP) {
        return Ok(data.to_vec());
    }
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take(cap.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|_e| FormatError::Corrupt("not a valid SVGZ"))?;
    if u64::try_from(out.len()).unwrap_or(u64::MAX) > cap {
        return Err(FormatError::TooLarge { width: 0, height: 0 });
    }
    Ok(out)
}

/// Whether the first element of `head` (after a BOM, whitespace, the XML declaration, comments
/// and a DOCTYPE) is `svg`, with or without a namespace prefix.
fn root_is_svg(head: &[u8]) -> bool {
    let mut rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    loop {
        let trimmed =
            rest.iter().position(|b| !b.is_ascii_whitespace()).and_then(|i| rest.get(i..));
        let Some(r) = trimmed else { return false };
        if let Some(after) = r.strip_prefix(b"<?") {
            rest = skip_past(after, b"?>");
        } else if let Some(after) = r.strip_prefix(b"<!--") {
            rest = skip_past(after, b"-->");
        } else if let Some(after) = r.strip_prefix(b"<!") {
            // A DOCTYPE, possibly with an internal subset in brackets.
            rest = skip_doctype(after);
        } else if let Some(after) = r.strip_prefix(b"<") {
            let name: Vec<u8> = after
                .iter()
                .take_while(|b| !b.is_ascii_whitespace() && **b != b'>' && **b != b'/')
                .copied()
                .collect();
            let local = name.rsplit(|&b| b == b':').next().unwrap_or(&name);
            return local == b"svg";
        } else {
            return false;
        }
    }
}

fn skip_past<'a>(data: &'a [u8], end: &[u8]) -> &'a [u8] {
    data.windows(end.len())
        .position(|w| w == end)
        .and_then(|i| data.get(i.saturating_add(end.len())..))
        .unwrap_or_default()
}

fn skip_doctype(data: &[u8]) -> &[u8] {
    let mut depth = 0usize;
    for (i, &b) in data.iter().enumerate() {
        match b {
            b'[' => depth = depth.saturating_add(1),
            b']' => depth = depth.saturating_sub(1),
            b'>' if depth == 0 => return data.get(i.saturating_add(1)..).unwrap_or_default(),
            _ => {}
        }
    }
    &[]
}

/// An SVG, or an SVGZ whose inflated head is one (plan §5).
fn looks_like_svg(head: &[u8]) -> bool {
    let window = head.get(..SNIFF_WINDOW.min(head.len())).unwrap_or(head);
    if head.starts_with(GZIP) {
        // The head of the inflated text; a gzip stream cut short here still yields it.
        let mut inflated = Vec::new();
        let read = flate2::read::GzDecoder::new(head)
            .take(u64::try_from(SNIFF_WINDOW).unwrap_or(4096))
            .read_to_end(&mut inflated);
        return (read.is_ok() || !inflated.is_empty()) && root_is_svg(&inflated);
    }
    root_is_svg(window)
}

/// The system's fonts, scanned once per process (memory-mapped: only their headers are read).
/// Measured on the owner's desktop (659 fonts, 2026-12-13): 43-170 ms warm to cold, against
/// 350-780 ms reading every file whole; so the scan starts on a thread as soon as the probe sees
/// text, and runs while the window manager maps the window.
#[expect(
    clippy::disallowed_methods,
    reason = "SVG text is drawn with the system's fonts (owner, 2026-12-13; plan §2)"
)]
static FONTS: std::sync::LazyLock<std::sync::Arc<usvg::fontdb::Database>> =
    std::sync::LazyLock::new(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        installed_generics(&mut db);
        std::sync::Arc::new(db)
    });

/// The resolver over [`FONTS`]; it waits for the scan if it is still running.
static SYSTEM_FONTS: std::sync::LazyLock<usvg::FontdbResolver> =
    std::sync::LazyLock::new(|| usvg::FontdbResolver::new(|| std::sync::Arc::clone(&*FONTS)));

/// Whether the SVG may have text: a `text` element, with any prefix (`<text` or `:text`, then a
/// space, `>` or `/`). Only decides whether to start the font scan early; a false positive
/// (the word in a comment) costs a scan, never a wrong image.
fn has_text(svg: &[u8]) -> bool {
    svg.windows(6).any(|w| {
        matches!(w, [b'<' | b':', b't', b'e', b'x', b't', end] if end.is_ascii_whitespace() || *end == b'>' || *end == b'/')
    })
}

/// Generic families (`sans-serif`, `serif`, `monospace`) mapped to installed fonts. fontdb takes
/// the first name in fontconfig's preference list even when that font is not installed, which
/// left generic text undrawn (M3: zero glyphs with `DejaVu` installed). Its choice stays if
/// installed; otherwise the first installed of the usual Linux preferences; otherwise any.
fn installed_generics(db: &mut usvg::fontdb::Database) {
    use usvg::fontdb::Family;
    type Set = fn(&mut usvg::fontdb::Database, String);
    let installed = |db: &usvg::fontdb::Database, name: &str| {
        db.faces().any(|f| f.families.iter().any(|(family, _)| family.eq_ignore_ascii_case(name)))
    };
    let any = db.faces().find_map(|f| f.families.first().map(|(name, _)| name.clone()));
    let generics: [(Family<'_>, &[&str], Set); 3] = [
        (
            Family::SansSerif,
            &["DejaVu Sans", "Noto Sans", "Liberation Sans", "Cantarell", "Arial", "FreeSans"],
            usvg::fontdb::Database::set_sans_serif_family::<String>,
        ),
        (
            Family::Serif,
            &["DejaVu Serif", "Noto Serif", "Liberation Serif", "Times New Roman", "FreeSerif"],
            usvg::fontdb::Database::set_serif_family::<String>,
        ),
        (
            Family::Monospace,
            &["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono", "Courier New", "FreeMono"],
            usvg::fontdb::Database::set_monospace_family::<String>,
        ),
    ];
    for (generic, preferred, set) in generics {
        let current = db.family_name(&generic).to_owned();
        if installed(db, &current) {
            continue;
        }
        let choice = preferred
            .iter()
            .find(|name| installed(db, name))
            .map(|name| (*name).to_owned())
            .or_else(|| any.clone());
        if let Some(name) = choice {
            set(db, name);
        }
    }
}

/// Parses `svg`, with the system's fonts for its text if `fonts`, or none (sizes only).
fn parse(svg: &[u8], fonts: bool) -> Result<usvg::Tree, FormatError> {
    let options = usvg::Options::default();
    let mut resolvers = usvg::Resolvers::default();
    if fonts {
        resolvers.font = &*SYSTEM_FONTS;
    }
    usvg::Tree::from_data(svg, &options, &resolvers)
        .map_err(|_e| FormatError::Corrupt("not a valid SVG"))
}

/// The intrinsic size, rounded up, scaled down to fit `limits` if it exceeds them.
fn intrinsic(tree: &usvg::Tree, limits: Limits) -> Result<Size, FormatError> {
    let s = tree.size();
    let (w, h) = (f64::from(s.width()), f64::from(s.height()));
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(FormatError::Corrupt("an SVG without a size"));
    }
    let side = f64::from(limits.max_side);
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "a pixel cap far below 2^52"
    )]
    let pixels = limits.max_pixels as f64;
    let scale = (side / w).min(side / h).min((pixels / (w * h)).sqrt()).min(1.0);
    let to_px = |v: f64| {
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to 1..=max_side first"
        )]
        let px = (v * scale).ceil().clamp(1.0, side) as u32;
        px
    };
    Size::new(to_px(w), to_px(h)).ok_or(FormatError::Corrupt("an SVG without a size"))
}

impl Format for Svg {
    fn name(&self) -> &'static str {
        "svg"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/svg+xml", "image/svg+xml-compressed"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_svg)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let svg = text(data, MAX_INFLATED)?;
        let tree = parse(&svg, false)?;
        if has_text(&svg) {
            // Detached: the scan's result is a static, and decode waits for it if needed. A thread
            // that cannot be had (the helper's address-space cap) is not an error: decode scans
            // the fonts itself. `thread::spawn` would panic there (docs/panic-sites.txt).
            #[expect(
                clippy::disallowed_methods,
                reason = "the font scan overlaps the window manager's map (plan §2)"
            )]
            drop(std::thread::Builder::new().spawn(|| std::sync::LazyLock::force(&FONTS)));
        }
        let stored = intrinsic(&tree, limits)?;
        limits.check(stored)?;
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc: None })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        let svg = text(data, MAX_INFLATED)?;
        let tree = parse(&svg, true)?;
        // Drawn at the hint, within the intrinsic size; the aspect comes from the hint, which
        // the planner made from the intrinsic size.
        let size = Size::new(
            hint.width().min(info.stored.width()),
            hint.height().min(info.stored.height()),
        )
        .ok_or(FormatError::Corrupt("zero-sized SVG target"))?;
        limits.check(size)?;
        let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height())
            .ok_or(FormatError::TooLarge { width: size.width(), height: size.height() })?;
        let s = tree.size();
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "pixel sizes far below 2^24"
        )]
        let transform = tiny_skia::Transform::from_scale(
            size.width() as f32 / s.width(),
            size.height() as f32 / s.height(),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        Raster::new(size, Channels::Rgba, pixmap.take_demultiplied())
    }
}

#[cfg(test)]
mod tests {
    use super::{Svg, looks_like_svg, root_is_svg};
    use cartouche_format::{Channels, Format, Limits, Size};

    const RED_SQUARE: &[u8] =
        b"<svg xmlns='http://www.w3.org/2000/svg' width='40' height='20'><rect width='20' height='20' fill='red'/></svg>";

    #[test]
    fn the_root_element_decides_after_declarations_comments_and_doctype() {
        assert!(root_is_svg(b"\xef\xbb\xbf<?xml version='1.0'?>\n<!-- hi -->\n<!DOCTYPE svg [ <!ENTITY a 'b'> ]>\n<svg>"));
        assert!(root_is_svg(b"<svg:svg xmlns:svg='http://www.w3.org/2000/svg'>"));
        assert!(!root_is_svg(b"<html><svg></svg></html>"));
        assert!(!root_is_svg(b"plain text <svg>"));
        assert!(!looks_like_svg(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn rendered_at_the_hint_never_above_the_intrinsic_size() {
        let info = Svg.probe(RED_SQUARE, Limits::default()).unwrap();
        assert_eq!(info.stored, Size::new(40, 20).unwrap());
        let half =
            Svg.decode(RED_SQUARE, &info, Size::new(20, 10).unwrap(), Limits::default()).unwrap();
        assert_eq!((half.size, half.channels), (Size::new(20, 10).unwrap(), Channels::Rgba));
        // Left half red and opaque, right half transparent.
        assert_eq!(&half.pixels[..4], &[255, 0, 0, 255]);
        assert_eq!(half.pixels[(20 * 10 - 1) * 4 + 3], 0);
        let big =
            Svg.decode(RED_SQUARE, &info, Size::new(400, 200).unwrap(), Limits::default()).unwrap();
        assert_eq!(big.size, info.stored);
    }

    #[test]
    fn an_oversized_declaration_is_scaled_to_the_limits_not_refused() {
        let huge = b"<svg xmlns='http://www.w3.org/2000/svg' width='1000000' height='500000'/>";
        let info = Svg.probe(huge, Limits::default()).unwrap();
        assert!(info.stored.width() <= 65_535 && info.stored.pixels() <= 200_000_000);
        assert_eq!(info.stored.width() / info.stored.height(), 2);
    }

    #[test]
    fn an_svgz_that_inflates_past_its_cap_is_refused() {
        // A decompression bomb: an SVG head, then 65 MiB of spaces, about 64 KiB gzipped.
        use std::io::Write as _;
        let mut gz = Vec::new();
        {
            let mut e = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            e.write_all(b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>")
                .unwrap();
            let spaces = vec![b' '; 1 << 20];
            for _ in 0..65 {
                e.write_all(&spaces).unwrap();
            }
            e.write_all(b"</svg>").unwrap();
        }
        assert!(gz.len() < 1 << 20, "the bomb itself is small");
        assert!(matches!(
            Svg.probe(&gz, Limits::default()),
            Err(cartouche_format::FormatError::TooLarge { .. })
        ));
    }

    #[test]
    fn the_side_limit_alone_scales_a_large_declaration() {
        let wide = b"<svg xmlns='http://www.w3.org/2000/svg' width='1000' height='500'/>";
        let side_bound =
            Limits { max_side: 100, max_pixels: 1 << 40, max_bytes: 1 << 20, max_work: 1 << 34 };
        assert_eq!(Svg.probe(wide, side_bound).unwrap().stored, Size::new(100, 50).unwrap());
        let tall = b"<svg xmlns='http://www.w3.org/2000/svg' width='500' height='1000'/>";
        assert_eq!(Svg.probe(tall, side_bound).unwrap().stored, Size::new(50, 100).unwrap());
        let zero = b"<svg xmlns='http://www.w3.org/2000/svg' width='0' height='10'/>";
        assert!(Svg.probe(zero, Limits::default()).is_err());
    }

    #[test]
    fn text_is_drawn_and_svgz_inflates() {
        // A black "W" on white, large: drawn, some pixels come out dark.
        let with_text = b"<svg xmlns='http://www.w3.org/2000/svg' width='60' height='60'><rect width='60' height='60' fill='white'/><text x='5' y='50' font-size='50' font-family='sans-serif'>W</text></svg>";
        let info = Svg.probe(with_text, Limits::default()).unwrap();
        let r = Svg.decode(with_text, &info, info.stored, Limits::default()).unwrap();
        let dark = r.pixels.as_chunks::<4>().0.iter().filter(|p| p[0] < 64).count();
        assert!(dark > 100, "only {dark} dark pixels: was the text drawn?");
        let mut gz = Vec::new();
        {
            use std::io::Write as _;
            let mut e = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            e.write_all(RED_SQUARE).unwrap();
        }
        assert!(Svg.magic().matches(&gz));
        // A head cut short mid-stream still sniffs: the inflated part is enough.
        assert!(Svg.magic().matches(&gz[..gz.len() / 2]));
        assert!(!Svg.magic().matches(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3]));
        assert_eq!(Svg.probe(&gz, Limits::default()).unwrap().stored, Size::new(40, 20).unwrap());
    }
}
