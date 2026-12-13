//! Property test (TS-16): any sequence of view keys reduces to one orientation that maps every
//! pixel exactly as applying the keys one by one would.

use cartouche_format::{Orientation, Size};
use proptest::prelude::*;

fn key(k: u8, o: Orientation) -> Orientation {
    match k % 4 {
        0 => o.rotate_cw(),
        1 => o.rotate_ccw(),
        2 => o.flip_horizontal(),
        _ => o.flip_vertical(),
    }
}

proptest! {
    #[test]
    fn key_sequences_reduce_exactly(
        exif in 1u16..=8,
        keys in proptest::collection::vec(0u8..4, 0..24),
        w in 1u32..6,
        h in 1u32..6,
    ) {
        let stored = Size::new(w, h).unwrap();
        let start = Orientation::from_exif(exif).unwrap();
        let reduced = keys.iter().fold(start, |o, k| key(*k, o));
        for y in 0..h {
            for x in 0..w {
                // Apply the file's orientation, then each key as its own step.
                let mut size = start.display_size(stored);
                let mut at = start.map_pixel(stored, x, y).unwrap();
                for k in &keys {
                    let step = key(*k, Orientation::Identity);
                    at = step.map_pixel(size, at.0, at.1).unwrap();
                    size = step.display_size(size);
                }
                prop_assert_eq!(reduced.map_pixel(stored, x, y), Some(at));
                prop_assert_eq!(reduced.display_size(stored), size);
            }
        }
    }
}
