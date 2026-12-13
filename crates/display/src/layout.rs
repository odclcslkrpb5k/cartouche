//! The byte layout of a frame, derived from the window's visual and the server's image byte
//! order (docs/plan.md §4.1), never assumed: a VNC server's depth-16 or a depth-30 visual must
//! fail clearly, not show garbage.

use cartouche_format::PixelLayout;
use std::fmt;

/// The server's `image_byte_order` from the connection setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteOrder {
    LsbFirst,
    MsbFirst,
}

/// What the server says about the visual and its pixmap format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualFormat {
    pub depth: u8,
    pub bits_per_pixel: u8,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub byte_order: ByteOrder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// A visual Cartouche does not draw into (depth 16, depth 30, palettes, odd masks).
    Unsupported { depth: u8, bits_per_pixel: u8 },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { depth, bits_per_pixel } => write!(
                f,
                "unsupported visual: depth {depth}, {bits_per_pixel} bits per pixel \
                 (Cartouche draws 24- and 32-bit true colour)"
            ),
        }
    }
}

impl std::error::Error for LayoutError {}

/// The layout for `format`, or why there is none.
///
/// # Errors
/// [`LayoutError::Unsupported`] for anything but 8-bit channels at red 0xff0000, green 0xff00,
/// blue 0xff in a 32-bit pixel.
pub fn layout_for(format: VisualFormat) -> Result<PixelLayout, LayoutError> {
    let rgb888 = (format.red_mask, format.green_mask, format.blue_mask)
        == (0x00ff_0000, 0x0000_ff00, 0x0000_00ff);
    if !matches!(format.depth, 24 | 32) || format.bits_per_pixel != 32 || !rgb888 {
        return Err(LayoutError::Unsupported {
            depth: format.depth,
            bits_per_pixel: format.bits_per_pixel,
        });
    }
    Ok(match format.byte_order {
        ByteOrder::LsbFirst => PixelLayout::Bgrx,
        ByteOrder::MsbFirst => PixelLayout::Xrgb,
    })
}

#[cfg(test)]
mod tests {
    use super::{ByteOrder, LayoutError, VisualFormat, layout_for};
    use cartouche_format::PixelLayout;

    #[test]
    fn only_depths_24_and_32_are_drawn_whatever_the_masks() {
        // Depth 30 with 32 bits per pixel and 8-bit masks: refused by its depth alone.
        let odd = truecolor(30, ByteOrder::LsbFirst);
        assert_eq!(
            layout_for(odd),
            Err(LayoutError::Unsupported { depth: 30, bits_per_pixel: 32 })
        );
        assert_eq!(
            LayoutError::Unsupported { depth: 16, bits_per_pixel: 16 }.to_string(),
            "unsupported visual: depth 16, 16 bits per pixel (Cartouche draws 24- and 32-bit true \
             colour)"
        );
    }

    fn truecolor(depth: u8, byte_order: ByteOrder) -> VisualFormat {
        VisualFormat {
            depth,
            bits_per_pixel: 32,
            red_mask: 0x00ff_0000,
            green_mask: 0x0000_ff00,
            blue_mask: 0x0000_00ff,
            byte_order,
        }
    }

    #[test]
    fn this_hosts_visual_is_bgrx() {
        assert_eq!(layout_for(truecolor(24, ByteOrder::LsbFirst)), Ok(PixelLayout::Bgrx));
        assert_eq!(layout_for(truecolor(32, ByteOrder::LsbFirst)), Ok(PixelLayout::Bgrx));
    }

    #[test]
    fn a_big_endian_server_is_xrgb() {
        assert_eq!(layout_for(truecolor(24, ByteOrder::MsbFirst)), Ok(PixelLayout::Xrgb));
    }

    #[test]
    fn vnc_depth_16_and_depth_30_are_refused() {
        let mut vnc = truecolor(16, ByteOrder::LsbFirst);
        vnc.bits_per_pixel = 16;
        (vnc.red_mask, vnc.green_mask, vnc.blue_mask) = (0xf800, 0x07e0, 0x001f);
        assert_eq!(
            layout_for(vnc),
            Err(LayoutError::Unsupported { depth: 16, bits_per_pixel: 16 })
        );
        let mut deep = truecolor(30, ByteOrder::LsbFirst);
        (deep.red_mask, deep.green_mask, deep.blue_mask) = (0x3ff0_0000, 0x000f_fc00, 0x0000_03ff);
        assert!(layout_for(deep).is_err());
    }

    #[test]
    fn swapped_masks_are_refused() {
        let mut bgr = truecolor(24, ByteOrder::LsbFirst);
        (bgr.red_mask, bgr.blue_mask) = (0x0000_00ff, 0x00ff_0000);
        assert!(layout_for(bgr).is_err());
    }
}
