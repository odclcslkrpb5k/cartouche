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

/// Whether one size is the other made larger or smaller, but for a pixel lost to rounding: drawn in
/// the other's place, a picture of it is not distorted.
#[must_use]
pub fn same_shape(one: Size, other: Size) -> bool {
    let across = u64::from(one.width()).saturating_mul(other.height().into());
    let down = u64::from(one.height()).saturating_mul(other.width().into());
    let pixel = u64::from(other.width()).saturating_add(other.height().into());
    across.abs_diff(down) < pixel
}

/// How large a file is shown that has a picture and a film: as its picture, or as its film where that begins with a
/// frame stored smaller than it is to be seen (`film`: as large as the film says, if it does).
#[must_use]
pub fn shown_size(picture: Size, film: Option<(u32, u32)>) -> Size {
    film.and_then(|(width, height)| Size::new(width, height))
        .filter(|film| {
            film.width() >= picture.width()
                && film.height() >= picture.height()
                && same_shape(picture, *film)
        })
        .unwrap_or(picture)
}

#[cfg(test)]
mod tests {
    use super::{Size, same_shape};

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

    fn size(width: u32, height: u32) -> Size {
        Size::new(width, height).unwrap()
    }

    #[test]
    fn a_shape_is_the_same_but_for_a_pixel_lost_to_rounding() {
        assert!(same_shape(size(32, 24), size(64, 48)) && same_shape(size(64, 48), size(32, 24)));
        assert!(same_shape(size(33, 25), size(65, 49)), "halves, rounded up");
        assert!(!same_shape(size(48, 64), size(64, 48)), "turned");
        // From 64 and 48 together (112) on it is another: here by 96, and by 112 itself.
        assert!(same_shape(size(62, 48), size(64, 48)));
        assert!(!same_shape(size(61, 44), size(64, 48)) && !same_shape(size(61, 48), size(64, 48)));
    }
}
