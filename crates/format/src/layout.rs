/// How one pixel's four bytes are laid out in a frame, in memory order. `display` derives it
/// from the window's visual and the server's byte order (docs/plan.md §4.1); the pipeline writes
/// frames in it, and never sees X.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelLayout {
    /// Blue, green, red, unused: 24-bit true colour on a little-endian server (this host).
    Bgrx,
    /// Unused, red, green, blue: the same visual on a big-endian server.
    Xrgb,
}

impl PixelLayout {
    /// The four bytes of an opaque pixel of colour (`r`, `g`, `b`).
    #[must_use]
    pub fn encode(self, r: u8, g: u8, b: u8) -> [u8; 4] {
        match self {
            Self::Bgrx => [b, g, r, 0xff],
            Self::Xrgb => [0xff, r, g, b],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PixelLayout;

    #[test]
    fn encodes_in_memory_order() {
        assert_eq!(PixelLayout::Bgrx.encode(1, 2, 3), [3, 2, 1, 0xff]);
        assert_eq!(PixelLayout::Xrgb.encode(1, 2, 3), [0xff, 1, 2, 3]);
    }
}
