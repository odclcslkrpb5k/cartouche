use std::num::NonZeroU32;

/// A width and height in pixels, both at least 1. An image or window of zero size is not
/// representable, so no code downstream divides by zero or allocates an empty frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Size {
    width: NonZeroU32,
    height: NonZeroU32,
}

impl Size {
    /// `None` if either side is zero.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Option<Self> {
        Some(Self { width: NonZeroU32::new(width)?, height: NonZeroU32::new(height)? })
    }

    #[must_use]
    pub fn width(self) -> u32 {
        self.width.get()
    }

    #[must_use]
    pub fn height(self) -> u32 {
        self.height.get()
    }

    /// The same size with width and height exchanged.
    #[must_use]
    pub fn transposed(self) -> Self {
        Self { width: self.height, height: self.width }
    }

    /// Width × height, which cannot overflow a `u64`.
    #[must_use]
    pub fn pixels(self) -> u64 {
        // Saturating only to satisfy the no-panic lints: two u32 factors cannot overflow a u64.
        u64::from(self.width()).saturating_mul(u64::from(self.height()))
    }
}

#[cfg(test)]
mod tests {
    use super::Size;

    #[test]
    fn zero_sides_are_refused() {
        assert_eq!(Size::new(0, 5), None);
        assert_eq!(Size::new(5, 0), None);
        assert_eq!(Size::new(0, 0), None);
    }

    #[test]
    fn accessors_and_transpose() {
        let s = Size::new(4000, 3000).unwrap();
        assert_eq!((s.width(), s.height()), (4000, 3000));
        assert_eq!(s.transposed(), Size::new(3000, 4000).unwrap());
        assert_eq!(s.pixels(), 12_000_000);
    }

    #[test]
    fn pixels_of_the_largest_size_fit() {
        let s = Size::new(u32::MAX, u32::MAX).unwrap();
        assert_eq!(s.pixels(), u64::from(u32::MAX) * u64::from(u32::MAX));
    }
}
