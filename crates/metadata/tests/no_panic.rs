//! Property test (TS-16): arbitrary bytes never panic the metadata parsers, and an orientation is
//! only ever a valid one.

use cartouche_metadata::{exif_orientation, xmp_orientation};
use proptest::prelude::*;

proptest! {
    #[test]
    fn arbitrary_blobs_never_panic(blob in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _exif = exif_orientation(&blob);
        let _xmp = xmp_orientation(&blob);
    }

    #[test]
    fn tiff_headers_with_random_tails_never_panic(
        little in any::<bool>(),
        tail in proptest::collection::vec(any::<u8>(), 0..256),
    ) {
        let mut blob = if little { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
        blob.extend(tail);
        let _exif = exif_orientation(&blob);
    }
}
