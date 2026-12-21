//! The fuzz corpus replayed as an ordinary test on stable (docs/plan.md §9, TS-16): every input
//! through every registered format, and a count of how many decoded, so a corpus that silently
//! stopped exercising the decoders fails here (TS-6).
use cartouche_format::{Limits, Size};
use std::path::Path;

/// The seed corpus is the conformance fixtures (85 files); all of them must still decode.
const DECODED_FLOOR: usize = 85;

#[test]
fn the_corpus_replays_and_decodes() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus/decode");
    let limits =
        Limits { max_side: 4096, max_pixels: 4_000_000, max_bytes: 1 << 20, max_work: 1 << 30 };
    let mut decoded = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let data = std::fs::read(entry.unwrap().path()).unwrap();
        // As the fuzz target does: by content, else as a TGA.
        let Some(format) = cartouche_formats::sniff_named(&data, Some("tga")) else { continue };
        let Ok(info) = format.probe(&data, limits) else { continue };
        let third =
            Size::new(info.stored.width().div_ceil(3), info.stored.height().div_ceil(3)).unwrap();
        let full = format.decode(&data, &info, info.stored, limits);
        let reduced = format.decode(&data, &info, third, limits);
        if full.is_ok() && reduced.is_ok() {
            decoded += 1;
        }
    }
    assert!(
        decoded >= DECODED_FLOOR,
        "only {decoded} corpus inputs decoded (floor {DECODED_FLOOR})"
    );
}
