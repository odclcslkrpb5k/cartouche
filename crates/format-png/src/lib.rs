//! PNG and APNG (docs/plan.md §5), through the `png` crate. `decode` gives the image a viewer
//! without APNG support shows; `animation` composes the APNG frames (M6).
//!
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
use std::io::Cursor;
use std::sync::Arc;

#[derive(Debug)]
pub struct Png;

/// The `png` crate's own allocation cap: our pixel limit as 16-bit RGBA, plus headroom.
fn png_limits(limits: Limits) -> png::Limits {
    let bytes = limits.max_pixels.saturating_mul(8).saturating_add(64 << 20);
    png::Limits { bytes: usize::try_from(bytes).unwrap_or(usize::MAX) }
}

fn error(e: &png::DecodingError) -> FormatError {
    match e {
        png::DecodingError::IoError(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            FormatError::Truncated
        }
        png::DecodingError::IoError(_) => FormatError::Corrupt("unreadable PNG data"),
        png::DecodingError::Format(_) => FormatError::Corrupt("not a valid PNG"),
        png::DecodingError::Parameter(_) => FormatError::Unsupported("a PNG feature"),
        png::DecodingError::LimitsExceeded => FormatError::TooLarge { width: 0, height: 0 },
    }
}

fn reader<R: std::io::BufRead + std::io::Seek>(
    input: R,
    limits: Limits,
) -> Result<png::Reader<R>, FormatError> {
    let mut decoder = png::Decoder::new_with_limits(input, png_limits(limits));
    // Palettes and low bit depths to 8-bit, tRNS to alpha; 16-bit to 8 (M3 keeps the precision).
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.read_info().map_err(|e| error(&e))
}

impl Format for Png {
    fn name(&self) -> &'static str {
        "png"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/png", "image/apng"]
    }

    fn magic(&self) -> Magic {
        Magic::Strong(b"\x89PNG\r\n\x1a\n")
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let r = reader(Cursor::new(data), limits)?;
        let info = r.info();
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized PNG"))?;
        limits.check(stored)?;
        let orientation = info
            .exif_metadata
            .as_deref()
            .and_then(cartouche_metadata::exif_orientation)
            .unwrap_or(Orientation::Identity);
        Ok(ImageInfo { stored, orientation, icc: info.icc_profile.as_deref().map(<[u8]>::to_vec) })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let mut r = reader(Cursor::new(data), limits)?;
        let len = r.output_buffer_size().ok_or(FormatError::TooLarge {
            width: info.stored.width(),
            height: info.stored.height(),
        })?;
        let mut buf = vec![0u8; len];
        let frame = r.next_frame(&mut buf).map_err(|e| error(&e))?;
        buf.truncate(frame.buffer_size());
        let size = Size::new(frame.width, frame.height)
            .ok_or(FormatError::Corrupt("zero-sized PNG frame"))?;
        let (channels, pixels) = match frame.color_type {
            png::ColorType::Rgb => (Channels::Rgb, buf),
            png::ColorType::Rgba => (Channels::Rgba, buf),
            png::ColorType::Grayscale => {
                (Channels::Rgb, buf.iter().flat_map(|&l| [l, l, l]).collect())
            }
            png::ColorType::GrayscaleAlpha => (
                Channels::Rgba,
                buf.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect(),
            ),
            png::ColorType::Indexed => {
                return Err(FormatError::Unsupported("an unexpanded PNG palette"));
            }
        };
        Raster::new(size, channels, pixels)
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        let r = reader(Cursor::new(Arc::clone(&data)), limits)?;
        match r.info().animation_control {
            // One frame, or none, is a still image.
            Some(control) if control.num_frames > 1 => {
                Ok(Some(Box::new(ApngAnimation::new(data, info.stored, limits)?)))
            }
            Some(_) | None => Ok(None),
        }
    }
}

/// A decoded frame's pixels as RGBA.
fn to_rgba(color: png::ColorType, buf: &[u8]) -> Result<Vec<u8>, FormatError> {
    Ok(match color {
        png::ColorType::Rgba => buf.to_vec(),
        png::ColorType::Rgb => {
            buf.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect()
        }
        png::ColorType::Grayscale => buf.iter().flat_map(|&l| [l, l, l, 255]).collect(),
        png::ColorType::GrayscaleAlpha => {
            buf.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect()
        }
        png::ColorType::Indexed => {
            return Err(FormatError::Unsupported("an unexpanded PNG palette"));
        }
    })
}

/// `src` over `dst`, straight (not premultiplied) alpha, rounded.
fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = u32::from(dst[3]);
    // Alpha scaled by 255: sa·255 + da·(255 − sa).
    let keep = da.saturating_mul(255u32.saturating_sub(sa));
    let alpha = sa.saturating_mul(255).saturating_add(keep);
    let channel = |s: u8, d: u8| {
        let num = u32::from(s)
            .saturating_mul(sa)
            .saturating_mul(255)
            .saturating_add(u32::from(d).saturating_mul(keep))
            .saturating_add(alpha / 2);
        u8::try_from(num.checked_div(alpha).unwrap_or(0)).unwrap_or(u8::MAX)
    };
    let a = u8::try_from(alpha.saturating_add(127) / 255).unwrap_or(u8::MAX);
    [channel(src[0], dst[0]), channel(src[1], dst[1]), channel(src[2], dst[2]), a]
}

/// An APNG played: each frame blended onto the canvas, then disposed of as it asks.
struct ApngAnimation {
    data: Arc<[u8]>,
    limits: Limits,
    canvas: Size,
    reader: png::Reader<Cursor<Arc<[u8]>>>,
    /// Frames of the animation in a pass, and those still to come in this one.
    frames: u32,
    left: u32,
    /// The canvas, RGBA, transparent black at the start of each pass (APNG).
    image: Vec<u8>,
    saved: Option<Vec<u8>>,
    after: Option<(png::FrameControl, png::DisposeOp)>,
    buf: Vec<u8>,
    passes: Passes,
}

impl ApngAnimation {
    fn new(data: Arc<[u8]>, canvas: Size, limits: Limits) -> Result<Self, FormatError> {
        let too_large = FormatError::TooLarge { width: canvas.width(), height: canvas.height() };
        let len = usize::try_from(canvas.pixels())
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or(too_large)?;
        let reader = reader(Cursor::new(Arc::clone(&data)), limits)?;
        let mut anim = Self {
            data,
            limits,
            canvas,
            reader,
            frames: 0,
            left: 0,
            image: vec![0; len],
            saved: None,
            after: None,
            buf: Vec::new(),
            passes: Passes::Times(1),
        };
        anim.begin()?;
        Ok(anim)
    }

    /// Positions the reader at the first frame of the animation, passing by a default image
    /// that is not part of it (an IDAT with no frame control before it).
    fn begin(&mut self) -> Result<(), FormatError> {
        let control =
            self.reader.info().animation_control.ok_or(FormatError::Corrupt("not an APNG"))?;
        (self.frames, self.left) = (control.num_frames, control.num_frames);
        self.passes = match control.num_plays {
            0 => Passes::Forever,
            n => Passes::Times(n),
        };
        let size = self.reader.output_buffer_size().ok_or(FormatError::TooLarge {
            width: self.canvas.width(),
            height: self.canvas.height(),
        })?;
        self.buf = vec![0; size];
        if self.reader.info().frame_control.is_none() {
            self.reader.next_frame(&mut self.buf).map_err(|e| error(&e))?;
        }
        Ok(())
    }

    /// Byte ranges of each row of `fc`'s rectangle on the canvas, clipped.
    fn rows(&self, fc: &png::FrameControl) -> Vec<std::ops::Range<usize>> {
        let cw = usize::try_from(self.canvas.width()).unwrap_or(0);
        let ch = usize::try_from(self.canvas.height()).unwrap_or(0);
        let to = |v: u32| usize::try_from(v).unwrap_or(usize::MAX);
        let (left, top) = (to(fc.x_offset).min(cw), to(fc.y_offset).min(ch));
        let right = left.saturating_add(to(fc.width)).min(cw);
        let bottom = top.saturating_add(to(fc.height)).min(ch);
        (top..bottom)
            .map(|y| {
                let row = y.saturating_mul(cw);
                row.saturating_add(left).saturating_mul(4)
                    ..row.saturating_add(right).saturating_mul(4)
            })
            .collect()
    }
}

impl Animation for ApngAnimation {
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
        if self.left == 0 {
            return Ok(None);
        }
        match self.after.take() {
            Some((fc, png::DisposeOp::Background)) => {
                for range in self.rows(&fc) {
                    if let Some(row) = self.image.get_mut(range) {
                        row.fill(0);
                    }
                }
            }
            Some((_, png::DisposeOp::Previous)) => {
                if let Some(saved) = self.saved.take() {
                    self.image = saved;
                }
            }
            Some((_, png::DisposeOp::None)) | None => {}
        }
        let first = self.left == self.frames;
        let out = self.reader.next_frame(&mut self.buf).map_err(|e| error(&e))?;
        self.left = self.left.saturating_sub(1);
        let fc = self
            .reader
            .info()
            .frame_control
            .ok_or(FormatError::Corrupt("an APNG frame with no control"))?;
        let pixels =
            to_rgba(out.color_type, self.buf.get(..out.buffer_size()).unwrap_or_default())?;
        // "Previous" on the first frame is "background" (APNG).
        let dispose = match fc.dispose_op {
            png::DisposeOp::Previous if first => png::DisposeOp::Background,
            png::DisposeOp::Previous => png::DisposeOp::Previous,
            png::DisposeOp::Background => png::DisposeOp::Background,
            png::DisposeOp::None => png::DisposeOp::None,
        };
        if dispose == png::DisposeOp::Previous {
            self.saved = Some(self.image.clone());
        }
        let row_bytes = usize::try_from(fc.width).unwrap_or(0).saturating_mul(4).max(1);
        for (src, range) in pixels.chunks_exact(row_bytes).zip(self.rows(&fc)) {
            let Some(dst) = self.image.get_mut(range) else { continue };
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = match fc.blend_op {
                    png::BlendOp::Source => *s,
                    png::BlendOp::Over => over(*s, *d),
                };
            }
        }
        self.after = Some((fc, dispose));
        // delay_num / delay_den seconds; a denominator of 0 means 100 (APNG).
        let den = if fc.delay_den == 0 { 100 } else { u32::from(fc.delay_den) };
        let ms = u32::from(fc.delay_num).saturating_mul(1000).checked_div(den).unwrap_or(0);
        let raster = Raster::new(self.canvas, Channels::Rgba, self.image.clone())?;
        Ok(Some(Frame { raster, delay_ms: clamp_delay(ms) }))
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        self.reader = reader(Cursor::new(Arc::clone(&self.data)), self.limits)?;
        self.image.fill(0);
        self.saved = None;
        self.after = None;
        self.begin()
    }

    fn passes(&self) -> Passes {
        self.passes
    }
}

#[cfg(test)]
mod tests {
    use super::Png;
    use cartouche_format::{Format, FormatError, Limits};

    #[test]
    fn over_composes_straight_alpha_as_apng_says() {
        // The spec in floating point: a = sa + da(1 − sa); c = (cs·sa + cd·da(1 − sa)) / a.
        let spec = |s: [u8; 4], d: [u8; 4]| -> [f64; 4] {
            let (sa, da) = (f64::from(s[3]) / 255.0, f64::from(d[3]) / 255.0);
            let a = sa + da * (1.0 - sa);
            let c = |k: usize| (f64::from(s[k]) * sa + f64::from(d[k]) * da * (1.0 - sa)) / a;
            [c(0), c(1), c(2), a * 255.0]
        };
        for (s, d) in [
            ([255, 0, 0, 128], [48, 54, 0, 207]),
            ([0, 0, 255, 160], [10, 200, 30, 255]),
            ([255, 255, 255, 1], [0, 0, 0, 1]),
            ([12, 34, 56, 254], [200, 100, 50, 30]),
        ] {
            let got = super::over(s, d);
            for (k, want) in spec(s, d).into_iter().enumerate() {
                assert!((f64::from(got[k]) - want).abs() <= 1.0, "{s:?} over {d:?}: {got:?}");
            }
        }
        assert_eq!(super::over([1, 2, 3, 255], [9, 9, 9, 9]), [1, 2, 3, 255], "opaque replaces");
        assert_eq!(super::over([1, 2, 3, 0], [9, 9, 9, 9]), [9, 9, 9, 9], "clear leaves");
    }

    #[test]
    fn magic_is_the_png_signature() {
        assert!(Png.magic().matches(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!Png.magic().matches(b"\xff\xd8\xff"));
    }

    #[test]
    fn a_bare_signature_is_truncated_and_garbage_is_corrupt() {
        assert_eq!(Png.probe(b"\x89PNG\r\n\x1a\n", Limits::default()), Err(FormatError::Truncated));
        assert!(matches!(
            Png.probe(b"\x89PNG\r\n\x1a\n\0\0\0\x0dXXXXjunkjunkjunkjunk", Limits::default()),
            Err(FormatError::Corrupt(_))
        ));
    }
}
