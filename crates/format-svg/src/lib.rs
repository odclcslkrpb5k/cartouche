//! SVG and SVGZ (docs/plan.md §5), parsed by `usvg` and drawn by `resvg` (tiny-skia).
//!
//! A vector image is drawn at the size it will show: `decode` renders at the hint, never above
//! the intrinsic size the probe reported (fit never upscales). An intrinsic size beyond the
//! limits is scaled down to fit them, not refused: an SVG can always be drawn smaller.
//!
//! SVGZ is inflated here, with a cap, before usvg sees it (usvg's own inflate has none). Not
//! drawn yet: text (resvg's text support would add about 25 crates; pending the owner's
//! decision, an SVG with text shows without it and the title says so) and embedded raster
//! images (they would bring a second copy of every raster decoder). External files are never
//! read. Reads outside data, so it carries the no-panic lint block (docs/plan.md §7).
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

/// Whether the SVG has text that will not be drawn: a `text` element, with any prefix (`<text`
/// or `:text`, then a space, `>` or `/`). A mention inside a comment counts too: the note may
/// then say more than is true, never less.
fn has_text(svg: &[u8]) -> bool {
    svg.windows(6).any(|w| {
        matches!(w, [b'<' | b':', b't', b'e', b'x', b't', end] if end.is_ascii_whitespace() || *end == b'>' || *end == b'/')
    })
}

fn parse(svg: &[u8]) -> Result<usvg::Tree, FormatError> {
    let options = usvg::Options::default();
    usvg::Tree::from_data(svg, &options, &usvg::Resolvers::default())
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
        let tree = parse(&svg)?;
        let stored = intrinsic(&tree, limits)?;
        limits.check(stored)?;
        let note = has_text(&svg).then_some("text not shown");
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc: None, note })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        let svg = text(data, MAX_INFLATED)?;
        let tree = parse(&svg)?;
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
    use super::{Svg, has_text, looks_like_svg, root_is_svg};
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
        assert_eq!(info.note, None);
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
        let side_bound = Limits { max_side: 100, max_pixels: 1 << 40, max_bytes: 1 << 20 };
        assert_eq!(Svg.probe(wide, side_bound).unwrap().stored, Size::new(100, 50).unwrap());
        let tall = b"<svg xmlns='http://www.w3.org/2000/svg' width='500' height='1000'/>";
        assert_eq!(Svg.probe(tall, side_bound).unwrap().stored, Size::new(50, 100).unwrap());
        let zero = b"<svg xmlns='http://www.w3.org/2000/svg' width='0' height='10'/>";
        assert!(Svg.probe(zero, Limits::default()).is_err());
    }

    #[test]
    fn text_is_noted_and_svgz_inflates() {
        let with_text = b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><text x='1' y='5'>Hi</text></svg>";
        assert!(has_text(with_text));
        assert!(!has_text(RED_SQUARE));
        assert_eq!(Svg.probe(with_text, Limits::default()).unwrap().note, Some("text not shown"));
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
