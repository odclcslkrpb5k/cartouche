//! GIF (docs/plan.md §5), through the `gif` crate (`forbid(unsafe_code)`, as is its LZW decoder
//! `weezl`). The first frame is shown until M6 animates.
//!
//! The first frame is placed on the logical screen at its offset, transparent elsewhere, as
//! browsers show it. A first frame that reaches past the logical screen grows the canvas to
//! hold it, rather than being cut (plan §5, "GIF frames larger than the logical screen"). Reads
//! outside data, so it carries the no-panic lint block (docs/plan.md §7).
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
use std::io::Cursor;
use std::num::NonZeroU64;

#[derive(Debug)]
pub struct Gif;

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "a non-exhaustive upstream enum: truncation and limits are told apart, everything \
              else (LZW, format, missing codes, later variants) is a corrupt file"
)]
fn error(e: &gif::DecodingError) -> FormatError {
    match e {
        gif::DecodingError::UnexpectedEof => FormatError::Truncated,
        gif::DecodingError::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            FormatError::Truncated
        }
        gif::DecodingError::OutOfMemory | gif::DecodingError::MemoryLimit => {
            FormatError::TooLarge { width: 0, height: 0 }
        }
        _ => FormatError::Corrupt("not a valid GIF"),
    }
}

/// A decoder giving RGBA, its frame buffer capped by `limits` (as RGBA of the largest image).
fn decoder(data: &[u8], limits: Limits) -> Result<gif::Decoder<Cursor<&[u8]>>, FormatError> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let cap = NonZeroU64::new(limits.max_pixels.saturating_mul(4)).unwrap_or(NonZeroU64::MIN);
    options.set_memory_limit(gif::MemoryLimit::Bytes(cap));
    options.read_info(Cursor::new(data)).map_err(|e| error(&e))
}

/// The canvas: the logical screen, grown to hold a first frame that reaches past it.
fn canvas(screen: (u16, u16), frame: &gif::Frame<'_>) -> Option<Size> {
    let right = u32::from(frame.left).checked_add(u32::from(frame.width))?;
    let bottom = u32::from(frame.top).checked_add(u32::from(frame.height))?;
    Size::new(u32::from(screen.0).max(right), u32::from(screen.1).max(bottom))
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
        let mut d = decoder(data, limits)?;
        let screen = (d.width(), d.height());
        let frame = d
            .next_frame_info()
            .map_err(|e| error(&e))?
            .ok_or(FormatError::Corrupt("a GIF with no image"))?;
        let stored = canvas(screen, frame).ok_or(FormatError::Corrupt("zero-sized GIF"))?;
        limits.check(stored)?;
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc: None, note: None })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let mut d = decoder(data, limits)?;
        let screen = (d.width(), d.height());
        let frame = d
            .next_frame_info()
            .map_err(|e| error(&e))?
            .ok_or(FormatError::Corrupt("a GIF with no image"))?;
        let size = canvas(screen, frame).ok_or(FormatError::Corrupt("zero-sized GIF"))?;
        if size != info.stored {
            return Err(FormatError::Corrupt("the GIF changed between probe and decode"));
        }
        let too_large = FormatError::TooLarge { width: size.width(), height: size.height() };
        let to_usize = |v: u32| usize::try_from(v).map_err(|_e| too_large.clone());
        let (cw, ch) = (to_usize(size.width())?, to_usize(size.height())?);
        let (left, top, fw) =
            (usize::from(frame.left), usize::from(frame.top), usize::from(frame.width));
        let fills = left == 0
            && top == 0
            && u32::from(frame.width) == size.width()
            && u32::from(frame.height) == size.height();
        let len = cw.checked_mul(ch).and_then(|p| p.checked_mul(4)).ok_or(too_large.clone())?;
        let mut out = vec![0u8; len];
        if fills {
            // The usual case: decoded straight into the canvas, with no frame copy (M3
            // measurement: the copies cost 7 bytes a pixel).
            d.read_into_buffer(&mut out).map_err(|e| error(&e))?;
        } else {
            let mut part = vec![0u8; d.buffer_size()];
            d.read_into_buffer(&mut part).map_err(|e| error(&e))?;
            let row_bytes = fw.saturating_mul(4);
            for (y, row) in part.chunks_exact(row_bytes.max(1)).enumerate() {
                let at =
                    top.saturating_add(y).saturating_mul(cw).saturating_add(left).saturating_mul(4);
                if let Some(dst) = out.get_mut(at..at.saturating_add(row.len())) {
                    dst.copy_from_slice(row);
                }
            }
        }
        // Fully opaque (the frame covers the canvas and has no transparent index): no alpha,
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
        Raster::new(size, Channels::Rgba, out)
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
    fn a_full_opaque_frame_is_rgb() {
        let (size, channels, px) = decode(&gif((2, 2), 0, 0, 2, 2, 1, false)).unwrap();
        assert_eq!((size, channels), (Size::new(2, 2).unwrap(), Channels::Rgb));
        assert_eq!(px, [255, 0, 0].repeat(4));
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
        assert!(decode(&full[..full.len() - 12]).is_err());
        assert!(decode(b"GIF89a").is_err());
    }
}
