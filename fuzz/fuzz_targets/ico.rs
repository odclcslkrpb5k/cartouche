//! The ICO and CUR decoder alone, its largest entry, its work metered (fuzz_targets/metered.rs).
#![no_main]

#[path = "metered.rs"]
mod metered;

use cartouche_format::{FormatError, Limits, Meter, Raster};

fn largest(data: &[u8], limits: Limits, meter: &mut Meter) -> Result<Raster, FormatError> {
    cartouche_format_ico::decode_metered(data, None, limits, meter)
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| metered::check(data, largest));
