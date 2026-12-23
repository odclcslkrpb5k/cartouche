//! SVG and SVGZ (docs/plan.md §5), drawn by paranoid-svg: our owner's own renderer (plan §11), no
//! `unsafe`, its work metered and its memory bounded.
//!
//! A vector image is drawn at the size it will show: `decode` renders at the hint, never above
//! the intrinsic size the probe reported (fit never upscales). An intrinsic size beyond the
//! limits is scaled down to fit them, not refused: an SVG can always be drawn smaller.
//!
//! SVGZ is inflated here, with a cap. Text is drawn with the system's fonts (owner, 2026-12-13),
//! found once per helper process and only when an SVG's text needs one, in `decode`: the size never
//! depends on them, so the scan overlaps the window manager's map. paranoid-svg opens no file:
//! images are drawn from `data:` addresses only, and fonts are the bytes handed to it (`fonts`).
//! What it cannot draw it leaves out, and the raster says so. Reads outside data, so
//! it carries the no-panic lint block (docs/plan.md §7).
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
    TOO_MUCH_WORK,
};
use fonts::{FONTS, SystemFonts};
use std::io::Read as _;

mod fonts;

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

/// Whether the SVG may have text: a `text` element, with any prefix (`<text` or `:text`, then a
/// space, `>` or `/`). Only decides whether to start the font scan early; a false positive
/// (the word in a comment) costs a scan, never a wrong image.
fn has_text(svg: &[u8]) -> bool {
    svg.windows(6).any(|w| {
        matches!(w, [b'<' | b':', b't', b'e', b'x', b't', end] if end.is_ascii_whitespace() || *end == b'>' || *end == b'/')
    })
}

/// Our limits, in paranoid-svg's terms, work included, for a picture of at most `max_pixels`.
fn their_limits(limits: Limits, max_pixels: u64) -> paranoid_svg::Limits {
    paranoid_svg::Limits {
        max_side: limits.max_side,
        max_pixels,
        max_work: limits.max_work,
        ..paranoid_svg::Limits::default()
    }
}

fn error(e: paranoid_svg::Error) -> FormatError {
    match e {
        paranoid_svg::Error::NotSvg => FormatError::Corrupt("not a valid SVG"),
        paranoid_svg::Error::NoSize => FormatError::Corrupt("an SVG without a size"),
        paranoid_svg::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_svg::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_svg::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
        paranoid_svg::Error::Encoding => FormatError::Unsupported("an SVG in this encoding"),
        paranoid_svg::Error::NoFont => FormatError::Unsupported("an SVG font"),
    }
}

/// The intrinsic size, rounded up, scaled down to fit `limits` if it exceeds them.
fn intrinsic(info: paranoid_svg::Info, limits: Limits) -> Result<Size, FormatError> {
    let (w, h) = (info.width, info.height);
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
        let own = paranoid_svg::probe(&svg, their_limits(limits, limits.max_pixels), &mut 0)
            .map_err(error)?;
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
        let stored = intrinsic(own, limits)?;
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
        // Drawn at the hint, within the intrinsic size; the aspect comes from the hint, which
        // the planner made from the intrinsic size.
        let size = Size::new(
            hint.width().min(info.stored.width()),
            hint.height().min(info.stored.height()),
        )
        .ok_or(FormatError::Corrupt("zero-sized SVG target"))?;
        limits.check(size)?;
        let target = paranoid_svg::Size::new(size.width(), size.height())
            .ok_or(FormatError::Corrupt("zero-sized SVG target"))?;
        // Each layer of a drawing is as large as the picture: that, and no more, is allowed.
        let theirs = their_limits(limits, size.pixels());
        let image = paranoid_svg::render(&svg, target, &SystemFonts::default(), theirs, &mut 0)
            .map_err(error)?;
        let raster = Raster::new(size, Channels::Rgba, image.raster.into_samples())?;
        // Something missing is not always damage: Inkscape's own icons link to a file beside them,
        // which is not opened, and 11 of them hold nothing else (2026-12-23).
        if image.missing.damaged {
            raster.cut_short()
        } else if image.missing.is_nothing() {
            Ok(raster)
        } else {
            Ok(raster.left_out())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Svg, looks_like_svg, root_is_svg, their_limits};
    use cartouche_format::{Channels, Extent, Format, Limits, Size};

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

    #[test]
    fn a_sound_drawing_that_links_to_a_file_is_shown_without_it() {
        for (beside, dark) in [("", 0), ("<rect width='5' height='10'/>", 50)] {
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>{beside}<image width='9' height='9' href='beside.svg'/></svg>"
            );
            let info = Svg.probe(svg.as_bytes(), Limits::default()).unwrap();
            let r = Svg.decode(svg.as_bytes(), &info, info.stored, Limits::default()).unwrap();
            let opaque = r.pixels.as_chunks::<4>().0.iter().filter(|p| p[3] == 255).count();
            assert_eq!((r.extent, opaque), (Extent::LeftOut, dark));
        }
    }

    #[test]
    fn a_character_the_asked_font_lacks_comes_from_another() {
        // Arabic: in DejaVu Sans, not in DejaVu Serif.
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='60' height='60'><text x='5' y='40' font-size='40' font-family='DejaVu Serif'>\u{639}</text></svg>".as_bytes();
        let info = Svg.probe(svg, Limits::default()).unwrap();
        let r = Svg.decode(svg, &info, info.stored, Limits::default()).unwrap();
        assert_eq!(r.extent, Extent::Whole);
    }

    #[test]
    fn every_limit_is_handed_on() {
        let ours = Limits { max_side: 11, max_pixels: 22, max_bytes: 33, max_work: 44 };
        let theirs = their_limits(ours, 7);
        assert_eq!((theirs.max_side, theirs.max_pixels, theirs.max_work), (11, 7, 44));
    }

    #[test]
    fn a_drawing_cut_short_is_damaged_and_one_past_its_work_is_not() {
        let mut svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='40' height='20'><rect width='20' height='20'/>".to_vec();
        let draw = |svg: &[u8], limits| {
            let info = Svg.probe(svg, limits).unwrap();
            Svg.decode(svg, &info, info.stored, limits).unwrap().extent
        };
        assert_eq!(draw(&svg, Limits::default()), Extent::Damaged, "its end is not there");
        for _ in 0..2000 {
            svg.extend_from_slice(b"<circle r='20' fill-opacity='.1'/>");
        }
        svg.extend_from_slice(b"</svg>");
        assert_eq!(draw(&svg, Limits::default()), Extent::Whole);
        let little = Limits { max_work: 12_000_000, ..Limits::default() };
        assert_eq!(draw(&svg, little), Extent::LeftOut);
    }
}
