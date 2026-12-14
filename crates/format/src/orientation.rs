use crate::Size;

/// One of the 8 ways to lay a stored raster on screen: the symmetry group of the square.
///
/// The same 8 values are the EXIF orientations (docs/plan.md §4.4) and every state the view keys
/// `m`, `v`, `r` and `R` can reach (§4.5), so a file's orientation and the viewer's transform
/// compose into one value with [`Orientation::then`], and one folded write applies it.
///
/// Internally it is a horizontal mirror applied first (or not), then 0 to 3 clockwise quarter
/// turns. Composition is closed-form, with no table to get wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Orientation {
    /// EXIF 1: as stored.
    #[default]
    Identity,
    /// EXIF 2: mirrored left to right.
    FlipHorizontal,
    /// EXIF 3: turned half way.
    Rotate180,
    /// EXIF 4: mirrored top to bottom.
    FlipVertical,
    /// EXIF 5: mirrored about the top-left to bottom-right diagonal.
    Transpose,
    /// EXIF 6: turned a quarter clockwise.
    Rotate90,
    /// EXIF 7: mirrored about the top-right to bottom-left diagonal.
    Transverse,
    /// EXIF 8: turned a quarter counter-clockwise.
    Rotate270,
}

impl Orientation {
    pub const ALL: [Self; 8] = [
        Self::Identity,
        Self::FlipHorizontal,
        Self::Rotate180,
        Self::FlipVertical,
        Self::Transpose,
        Self::Rotate90,
        Self::Transverse,
        Self::Rotate270,
    ];

    /// The orientation an EXIF `Orientation` tag value names; `None` outside 1..=8.
    #[must_use]
    pub fn from_exif(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::Identity),
            2 => Some(Self::FlipHorizontal),
            3 => Some(Self::Rotate180),
            4 => Some(Self::FlipVertical),
            5 => Some(Self::Transpose),
            6 => Some(Self::Rotate90),
            7 => Some(Self::Transverse),
            8 => Some(Self::Rotate270),
            _ => None,
        }
    }

    #[must_use]
    pub fn exif(self) -> u16 {
        match self {
            Self::Identity => 1,
            Self::FlipHorizontal => 2,
            Self::Rotate180 => 3,
            Self::FlipVertical => 4,
            Self::Transpose => 5,
            Self::Rotate90 => 6,
            Self::Transverse => 7,
            Self::Rotate270 => 8,
        }
    }

    /// (mirror first, clockwise quarter turns after it).
    fn parts(self) -> (bool, u8) {
        match self {
            Self::Identity => (false, 0),
            Self::Rotate90 => (false, 1),
            Self::Rotate180 => (false, 2),
            Self::Rotate270 => (false, 3),
            Self::FlipHorizontal => (true, 0),
            Self::Transverse => (true, 1),
            Self::FlipVertical => (true, 2),
            Self::Transpose => (true, 3),
        }
    }

    fn from_parts(mirror: bool, turns: u8) -> Self {
        match (mirror, turns & 3) {
            (false, 1) => Self::Rotate90,
            (false, 2) => Self::Rotate180,
            (false, 3) => Self::Rotate270,
            (true, 0) => Self::FlipHorizontal,
            (true, 1) => Self::Transverse,
            (true, 2) => Self::FlipVertical,
            (true, 3) => Self::Transpose,
            // (false, 0), and no other value survives `& 3`.
            _ => Self::Identity,
        }
    }

    /// `self` applied first, then `next`. A mirror reverses the direction of any turn made
    /// before it, so turns made before a later mirror count backwards.
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        let (m1, k1) = self.parts();
        let (m2, k2) = next.parts();
        let k1 = if m2 { 4u8.wrapping_sub(k1) } else { k1 };
        Self::from_parts(m1 ^ m2, k1.wrapping_add(k2))
    }

    /// The view after the `r` key: a quarter turn clockwise.
    #[must_use]
    pub fn rotate_cw(self) -> Self {
        self.then(Self::Rotate90)
    }

    /// The view after the `R` key: a quarter turn counter-clockwise.
    #[must_use]
    pub fn rotate_ccw(self) -> Self {
        self.then(Self::Rotate270)
    }

    /// The view after the `m` key: mirrored left to right, as it is now shown.
    #[must_use]
    pub fn flip_horizontal(self) -> Self {
        self.then(Self::FlipHorizontal)
    }

    /// The view after the `v` key: mirrored top to bottom, as it is now shown.
    #[must_use]
    pub fn flip_vertical(self) -> Self {
        self.then(Self::FlipVertical)
    }

    /// The orientation that undoes this one: `self.then(self.inverse())` is the identity. Maps a
    /// displayed position back to the stored raster (zoomed viewports, docs/plan.md §4.5).
    #[must_use]
    pub fn inverse(self) -> Self {
        Self::ALL.into_iter().find(|o| self.then(*o) == Self::Identity).unwrap_or(Self::Identity)
    }

    /// True when the displayed raster's width is the stored raster's height.
    #[must_use]
    pub fn swaps_axes(self) -> bool {
        self.parts().1 & 1 == 1
    }

    /// The displayed size of a raster stored at `stored`.
    #[must_use]
    pub fn display_size(self, stored: Size) -> Size {
        if self.swaps_axes() { stored.transposed() } else { stored }
    }

    /// Where the stored pixel at (`x`, `y`) lands on screen; `None` if it lies outside `stored`.
    /// The reference mapping for tests and for the folded write's correctness (docs/plan.md §4.3).
    #[must_use]
    pub fn map_pixel(self, stored: Size, x: u32, y: u32) -> Option<(u32, u32)> {
        if x >= stored.width() || y >= stored.height() {
            return None;
        }
        let (mirror, turns) = self.parts();
        let (mut w, mut h) = (stored.width(), stored.height());
        let (mut x, mut y) = (x, y);
        if mirror {
            x = w.checked_sub(1)?.checked_sub(x)?;
        }
        for _ in 0..turns {
            // A clockwise quarter turn: (x, y) in w×h lands at (h-1-y, x) in h×w.
            (x, y) = (h.checked_sub(1)?.checked_sub(y)?, x);
            (w, h) = (h, w);
        }
        Some((x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::Orientation;
    use crate::Size;

    #[test]
    fn every_orientation_has_an_inverse_that_undoes_it() {
        use super::Orientation;
        let stored = crate::Size::new(5, 3).unwrap();
        for o in Orientation::ALL {
            let inv = o.inverse();
            assert_eq!(o.then(inv), Orientation::Identity, "{o:?}");
            assert_eq!(inv.then(o), Orientation::Identity, "{o:?}");
            let (x, y) = o.map_pixel(stored, 4, 1).unwrap();
            assert_eq!(inv.map_pixel(o.display_size(stored), x, y), Some((4, 1)), "{o:?}");
        }
    }

    #[test]
    fn exif_values_round_trip_and_others_are_refused() {
        for o in Orientation::ALL {
            assert_eq!(Orientation::from_exif(o.exif()), Some(o));
        }
        for bad in [0, 9, 255, u16::MAX] {
            assert_eq!(Orientation::from_exif(bad), None);
        }
    }

    #[test]
    fn exif_6_turns_a_quarter_clockwise() {
        // A 3x2 stored raster shows as 2x3; the stored top-left lands at the top-right.
        let stored = Size::new(3, 2).unwrap();
        let o = Orientation::from_exif(6).unwrap();
        assert_eq!(o.display_size(stored), Size::new(2, 3).unwrap());
        assert_eq!(o.map_pixel(stored, 0, 0), Some((1, 0)));
        assert_eq!(o.map_pixel(stored, 2, 1), Some((0, 2)));
    }

    #[test]
    fn every_exif_value_maps_like_the_specification() {
        // The stored corner (0, 0) of a 3x2 raster, per the EXIF 2.32 orientation table.
        let stored = Size::new(3, 2).unwrap();
        let want = [
            (1, (0, 0)),
            (2, (2, 0)),
            (3, (2, 1)),
            (4, (0, 1)),
            (5, (0, 0)),
            (6, (1, 0)),
            (7, (1, 2)),
            (8, (0, 2)),
        ];
        for (exif, corner) in want {
            let o = Orientation::from_exif(exif).unwrap();
            assert_eq!(o.map_pixel(stored, 0, 0), Some(corner), "EXIF {exif}");
        }
    }

    /// Applying `a` then `b` pixel by pixel equals applying the single composed orientation.
    #[test]
    fn composition_agrees_with_applying_one_after_the_other() {
        let stored = Size::new(3, 2).unwrap();
        for a in Orientation::ALL {
            for b in Orientation::ALL {
                let ab = a.then(b);
                let mid = a.display_size(stored);
                for y in 0..stored.height() {
                    for x in 0..stored.width() {
                        let (mx, my) = a.map_pixel(stored, x, y).unwrap();
                        let step = b.map_pixel(mid, mx, my).unwrap();
                        assert_eq!(ab.map_pixel(stored, x, y), Some(step), "{a:?} then {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn view_key_laws() {
        let o = Orientation::Identity;
        assert_eq!(o.rotate_cw().rotate_cw().rotate_cw().rotate_cw(), o);
        assert_eq!(o.rotate_cw().rotate_ccw(), o);
        assert_eq!(o.flip_horizontal().flip_horizontal(), o);
        assert_eq!(o.flip_vertical().flip_vertical(), o);
        // m then r shows the same as R then m.
        assert_eq!(o.flip_horizontal().rotate_cw(), o.rotate_ccw().flip_horizontal());
        // Both flips are a half turn.
        assert_eq!(o.flip_horizontal().flip_vertical(), Orientation::Rotate180);
        for a in Orientation::ALL {
            assert_eq!(a.then(Orientation::Identity), a);
            assert_eq!(Orientation::Identity.then(a), a);
        }
    }

    #[test]
    fn pixels_outside_the_raster_map_to_none() {
        let stored = Size::new(3, 2).unwrap();
        assert_eq!(Orientation::Rotate90.map_pixel(stored, 3, 0), None);
        assert_eq!(Orientation::Rotate90.map_pixel(stored, 0, 2), None);
    }
}
