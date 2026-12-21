//! What every per-format target asserts of a decoder Cartouche wrote (BD-10, TS-16): the work it
//! charges never passes the limit, a raster it gives is within the limits, and a decode that
//! succeeded had paid for all of it, so one unit less is refused.

use cartouche_format::{FormatError, Limits, Meter, Raster, TOO_MUCH_WORK};

/// Tight enough that the fuzzer explores logic, not allocation (the default allows 200 MP).
pub const LIMITS: Limits =
    Limits { max_side: 4096, max_pixels: 4_000_000, max_bytes: 1 << 20, max_work: 1 << 30 };

pub type Decode = fn(&[u8], Limits, &mut Meter) -> Result<Raster, FormatError>;

pub fn check(data: &[u8], decode: Decode) {
    let mut meter = Meter::new(LIMITS);
    let result = decode(data, LIMITS, &mut meter);
    let spent = meter.spent();
    assert!(spent <= LIMITS.max_work);
    let Ok(raster) = result else { return };
    assert!(LIMITS.check(raster.size).is_ok());
    assert!(spent > 0, "a decode that charged nothing");
    let short = Limits { max_work: spent - 1, ..LIMITS };
    assert_eq!(decode(data, short, &mut Meter::new(short)).err(), Some(TOO_MUCH_WORK));
}
