//! The TGA decoder alone, its work metered (fuzz_targets/metered.rs).
#![no_main]

#[path = "metered.rs"]
mod metered;

libfuzzer_sys::fuzz_target!(|data: &[u8]| metered::check(
    data,
    cartouche_format_tga::decode_metered
));
