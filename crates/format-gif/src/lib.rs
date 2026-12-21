//! GIF (docs/plan.md §5), through paranoid-gif: our owner's own decoder (plan §11, 2026-12-20),
//! no `unsafe`, its indices equal to giflib's, its work metered. `decode` gives the first frame;
//! `animation` composes every frame (M6).
//!
//! The first frame is placed on the logical screen at its offset, transparent elsewhere, as
//! browsers show it. A first frame that reaches past the logical screen grows the canvas to
//! hold it, rather than being cut (plan §5, "GIF frames larger than the logical screen"). A
//! first frame whose data ends early is shown as far as it goes, the rest transparent, and
//! marked incomplete; a later one in an animation ends the playback.
//! Reads outside data, so it carries the no-panic lint block (docs/plan.md §7).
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
    Animation, Channels, Format, FormatError, Frame, ImageInfo, Limits, Magic, Orientation, Passes,
    Raster, Size, clamp_delay,
};
use std::sync::Arc;

#[derive(Debug)]
pub struct Gif;

/// Our limits, in paranoid-gif's terms, work included (its allowance covers one pass).
fn their_limits(limits: Limits) -> paranoid_gif::Limits {
    paranoid_gif::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_gif::Error) -> FormatError {
    match e {
        paranoid_gif::Error::Truncated => FormatError::Truncated,
        paranoid_gif::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_gif::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_gif::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_gif::Error::WorkLimit => {
            FormatError::Corrupt("a GIF that takes too much work to decode")
        }
        paranoid_gif::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The canvas: the logical screen, grown to hold a first frame that reaches past it.
fn canvas(screen: (u16, u16), first: paranoid_gif::Rect) -> Option<Size> {
    let right = u32::from(first.left).checked_add(u32::from(first.width))?;
    let bottom = u32::from(first.top).checked_add(u32::from(first.height))?;
    Size::new(u32::from(screen.0).max(right), u32::from(screen.1).max(bottom))
}

/// An animation frame after the first, decoded in full, or refused: playback ends before it.
fn whole(frame: paranoid_gif::Frame) -> Result<paranoid_gif::Frame, FormatError> {
    if frame.complete() { Ok(frame) } else { Err(FormatError::Truncated) }
}

/// The frame as RGBA samples, or `None` for an image of no pixels (drawn as nothing).
fn rgba(frame: &paranoid_gif::Frame) -> Result<Option<Vec<u8>>, FormatError> {
    if frame.indices.is_empty() {
        return Ok(None);
    }
    Ok(Some(frame.rgba().map_err(error)?.into_samples()))
}

impl Format for Gif {
    fn name(&self) -> &'static str {
        "gif"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/gif"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"GIF8")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_gif::probe(data, their_limits(limits)).map_err(error)?;
        let first = info.first.ok_or(FormatError::Corrupt("a GIF with no image"))?;
        let stored = canvas((info.width, info.height), first)
            .ok_or(FormatError::Corrupt("zero-sized GIF"))?;
        limits.check(stored)?;
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc: None })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let mut frames = paranoid_gif::Frames::new(data, their_limits(limits)).map_err(error)?;
        let screen = (frames.info().width, frames.info().height);
        let frame = frames
            .next_frame()
            .map_err(error)?
            .ok_or(FormatError::Corrupt("a GIF with no image"))?;
        let size = canvas(screen, frame.rect).ok_or(FormatError::Corrupt("zero-sized GIF"))?;
        if size != info.stored {
            return Err(FormatError::Corrupt("the GIF changed between probe and decode"));
        }
        let too_large = FormatError::TooLarge { width: size.width(), height: size.height() };
        let to_usize = |v: u32| usize::try_from(v).map_err(|_e| too_large.clone());
        let (cw, ch) = (to_usize(size.width())?, to_usize(size.height())?);
        let r = frame.rect;
        let fills = r.left == 0
            && r.top == 0
            && u32::from(r.width) == size.width()
            && u32::from(r.height) == size.height();
        let len = cw.checked_mul(ch).and_then(|p| p.checked_mul(4)).ok_or(too_large.clone())?;
        let mut out = match (fills, rgba(&frame)?) {
            // The usual case: the frame is the canvas, with no copy.
            (true, Some(pixels)) => pixels,
            (_, part) => {
                let mut out = vec![0u8; len];
                let (left, top) = (usize::from(r.left), usize::from(r.top));
                let row_bytes = usize::from(r.width).saturating_mul(4).max(1);
                for (y, row) in part.unwrap_or_default().chunks_exact(row_bytes).enumerate() {
                    let at = top
                        .saturating_add(y)
                        .saturating_mul(cw)
                        .saturating_add(left)
                        .saturating_mul(4);
                    if let Some(dst) = out.get_mut(at..at.saturating_add(row.len())) {
                        dst.copy_from_slice(row);
                    }
                }
                out
            }
        };
        if out.len() != len {
            return Err(FormatError::Corrupt("a GIF frame of the wrong size"));
        }
        // Fully opaque (the frame covers the canvas and has no transparent pixel): no alpha,
        // compacted to RGB in place.
        if out.as_chunks::<4>().0.iter().all(|px| px[3] == 255) {
            let pixels = len / 4;
            for p in 0..pixels {
                let from = p.saturating_mul(4);
                out.copy_within(from..from.saturating_add(3), p.saturating_mul(3));
            }
            out.truncate(pixels.saturating_mul(3));
            return Raster::new(size, Channels::Rgb, out);
        }
        // Data that ended early leaves its missing pixels transparent, so it is always here.
        let raster = Raster::new(size, Channels::Rgba, out)?;
        if frame.complete() { Ok(raster) } else { raster.cut_short() }
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        Ok(Some(Box::new(GifAnimation::new(data, info.stored, limits)?)))
    }
}

/// A frame's rectangle on the canvas.
#[derive(Clone, Copy)]
struct Rect {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

/// A GIF played: each frame drawn on the canvas, then disposed of as it asks before the next.
struct GifAnimation {
    data: Arc<[u8]>,
    limits: Limits,
    canvas: Size,
    /// The frames of this pass; its work allowance covers the pass.
    frames: paranoid_gif::Frames<Arc<[u8]>>,
    /// The first frame of the pass is still to come.
    first: bool,
    /// The canvas, RGBA, transparent where nothing has been drawn (as browsers show it).
    image: Vec<u8>,
    /// The canvas before a frame that will be undone (disposal "previous").
    saved: Option<Vec<u8>>,
    /// The last frame shown and what to do with it before the next.
    after: Option<(Rect, paranoid_gif::Dispose)>,
    passes: Passes,
}

impl GifAnimation {
    fn new(data: Arc<[u8]>, canvas: Size, limits: Limits) -> Result<Self, FormatError> {
        let too_large = FormatError::TooLarge { width: canvas.width(), height: canvas.height() };
        let len = usize::try_from(canvas.pixels())
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or(too_large)?;
        let frames =
            paranoid_gif::Frames::new(Arc::clone(&data), their_limits(limits)).map_err(error)?;
        Ok(Self {
            data,
            limits,
            canvas,
            frames,
            first: true,
            image: vec![0; len],
            saved: None,
            after: None,
            passes: Passes::Times(1),
        })
    }

    /// The canvas width in pixels.
    fn width(&self) -> usize {
        usize::try_from(self.canvas.width()).unwrap_or(0)
    }

    /// Byte offsets of each row of `rect` that lies on the canvas, clipped.
    fn rows(&self, rect: Rect) -> Vec<std::ops::Range<usize>> {
        let (cw, ch) = (self.width(), usize::try_from(self.canvas.height()).unwrap_or(0));
        let right = rect.left.saturating_add(rect.width).min(cw);
        let bottom = rect.top.saturating_add(rect.height).min(ch);
        (rect.top.min(bottom)..bottom)
            .map(|y| {
                let row = y.saturating_mul(cw);
                let from = row.saturating_add(rect.left.min(right)).saturating_mul(4);
                from..row.saturating_add(right).saturating_mul(4)
            })
            .collect()
    }
}

impl Animation for GifAnimation {
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
        // The previous frame's disposal, now that it has been shown.
        match self.after.take() {
            Some((rect, paranoid_gif::Dispose::Background)) => {
                for range in self.rows(rect) {
                    if let Some(row) = self.image.get_mut(range) {
                        row.fill(0);
                    }
                }
            }
            Some((_, paranoid_gif::Dispose::Previous)) => {
                if let Some(saved) = self.saved.take() {
                    self.image = saved;
                }
            }
            Some((
                _,
                paranoid_gif::Dispose::Unspecified
                | paranoid_gif::Dispose::Keep
                | paranoid_gif::Dispose::Reserved(_),
            ))
            | None => {}
        }
        let Some(frame) = self.frames.next_frame().map_err(error)? else {
            return Ok(None);
        };
        // The first frame is shown as far as it goes, as a still is.
        let first = std::mem::replace(&mut self.first, false);
        let frame = if first { frame } else { whole(frame)? };
        let rect = Rect {
            left: usize::from(frame.rect.left),
            top: usize::from(frame.rect.top),
            width: usize::from(frame.rect.width),
            height: usize::from(frame.rect.height),
        };
        self.passes = match self.frames.loops() {
            Some(0) => Passes::Forever,
            // NETSCAPE's count is repeats after the first pass, as browsers play it.
            Some(n) => Passes::Times(u32::from(n).saturating_add(1)),
            None => Passes::Times(1),
        };
        if frame.dispose == paranoid_gif::Dispose::Previous {
            self.saved = Some(self.image.clone());
        }
        // Drawn over the canvas; a transparent pixel leaves what was there.
        let pixels = rgba(&frame)?.unwrap_or_default();
        let row_bytes = rect.width.saturating_mul(4).max(1);
        for (src, range) in pixels.chunks_exact(row_bytes).zip(self.rows(rect)) {
            let Some(dst) = self.image.get_mut(range) else { continue };
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                if s[3] != 0 {
                    *d = *s;
                }
            }
        }
        self.after = Some((rect, frame.dispose));
        let raster = Raster::new(self.canvas, Channels::Rgba, self.image.clone())?;
        let raster = if frame.complete() { raster } else { raster.cut_short()? };
        Ok(Some(Frame { raster, delay_ms: clamp_delay(u32::from(frame.delay).saturating_mul(10)) }))
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        self.frames = paranoid_gif::Frames::new(Arc::clone(&self.data), their_limits(self.limits))
            .map_err(error)?;
        self.first = true;
        self.image.fill(0);
        self.saved = None;
        self.after = None;
        Ok(())
    }

    fn passes(&self) -> Passes {
        self.passes
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test helpers build small files from known values"
)]
mod tests {
    use super::Gif;
    use cartouche_format::{Channels, Format, FormatError, Limits, Size};

    /// A GIF: `screen` size, a global palette of black and red (index 1), then one image at
    /// (`left`, `top`) of `w`×`h`, every pixel index `fill`, with index 0 transparent if asked.
    fn gif(
        screen: (u16, u16),
        left: u16,
        top: u16,
        w: u16,
        h: u16,
        fill: u8,
        transparent: bool,
    ) -> Vec<u8> {
        let mut v = b"GIF89a".to_vec();
        v.extend_from_slice(&screen.0.to_le_bytes());
        v.extend_from_slice(&screen.1.to_le_bytes());
        v.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 0, 0]); // 2-entry global palette
        if transparent {
            v.extend_from_slice(&[0x21, 0xf9, 4, 1, 0, 0, 0, 0]); // index 0 transparent
        }
        v.push(0x2c);
        for n in [left, top, w, h] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        v.push(0);
        // LZW, minimum code size 2: clear (4), then `fill` for each pixel, uncompressed (codes
        // of 3 bits, emitting a clear every few codes to keep the code size), then end (5).
        let mut bits: Vec<bool> = Vec::new();
        let code = |c: u16, n: usize, bits: &mut Vec<bool>| {
            (0..n).for_each(|i| bits.push(c >> i & 1 == 1));
        };
        let pixels = usize::from(w) * usize::from(h);
        code(4, 3, &mut bits);
        for i in 0..pixels {
            code(u16::from(fill), 3, &mut bits);
            if i % 2 == 1 {
                code(4, 3, &mut bits);
            }
        }
        code(5, 3, &mut bits);
        let bytes: Vec<u8> = bits
            .chunks(8)
            .map(|c| c.iter().enumerate().fold(0, |b, (i, &on)| b | (u8::from(on) << i)))
            .collect();
        v.push(2);
        for block in bytes.chunks(255) {
            v.push(block.len() as u8);
            v.extend_from_slice(block);
        }
        v.extend_from_slice(&[0, 0x3b]);
        v
    }

    fn decode(data: &[u8]) -> Result<(Size, Channels, Vec<u8>), FormatError> {
        let info = Gif.probe(data, Limits::default())?;
        Gif.decode(data, &info, info.stored, Limits::default())
            .map(|r| (r.size, r.channels, r.pixels))
    }

    #[test]
    fn our_limits_reach_the_decoder() {
        let ours = Limits { max_side: 100, max_pixels: 5000, max_bytes: 0, max_work: 12_345 };
        let theirs = super::their_limits(ours);
        assert_eq!((theirs.max_side, theirs.max_pixels), (100, 5000));
        assert_eq!(theirs.max_work, 12_345);
    }

    #[test]
    fn a_full_opaque_frame_is_rgb() {
        let (size, channels, px) = decode(&gif((2, 2), 0, 0, 2, 2, 1, false)).unwrap();
        assert_eq!((size, channels), (Size::new(2, 2).unwrap(), Channels::Rgb));
        assert_eq!(px, [255, 0, 0].repeat(4));
    }

    #[test]
    fn a_frame_at_the_origin_smaller_than_the_canvas_is_placed_not_stretched() {
        // 1x1 at (0, 0) on a 3x2 screen: one red pixel, the rest transparent, rows intact.
        let (size, channels, px) = decode(&gif((3, 2), 0, 0, 1, 1, 1, false)).unwrap();
        assert_eq!((size, channels), (Size::new(3, 2).unwrap(), Channels::Rgba));
        assert_eq!(px[..4], [255, 0, 0, 255]);
        assert!(px[4..].iter().all(|&b| b == 0), "{px:?}");
        // As wide as the screen but not as tall.
        let (_, _, px) = decode(&gif((2, 2), 0, 0, 2, 1, 1, false)).unwrap();
        assert_eq!(px, [255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Narrower than the screen and two rows tall: each row lands on its own canvas row (a
        // frame taken as filling the canvas would put both pixels on the first row).
        let (_, _, px) = decode(&gif((2, 2), 0, 0, 1, 2, 1, false)).unwrap();
        assert_eq!(px, [255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn a_frame_at_an_offset_leaves_the_rest_transparent() {
        let (size, channels, px) = decode(&gif((3, 1), 1, 0, 1, 1, 1, false)).unwrap();
        assert_eq!((size, channels), (Size::new(3, 1).unwrap(), Channels::Rgba));
        assert_eq!(px, [0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn a_frame_past_the_logical_screen_grows_the_canvas() {
        let (size, _, _) = decode(&gif((2, 2), 1, 1, 2, 2, 1, false)).unwrap();
        assert_eq!(size, Size::new(3, 3).unwrap());
    }

    #[test]
    fn the_transparent_index_is_alpha_zero_and_truncation_is_an_error() {
        let (_, channels, px) = decode(&gif((1, 1), 0, 0, 1, 1, 0, true)).unwrap();
        assert_eq!((channels, px[3]), (Channels::Rgba, 0));
        let full = gif((4, 4), 0, 0, 4, 4, 1, false);
        assert!(decode(&full[..full.len() - 12]).is_err(), "no pixel of it can be read");
        assert!(decode(b"GIF89a").is_err());
    }
}
