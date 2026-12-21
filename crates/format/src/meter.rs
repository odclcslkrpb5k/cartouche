//! The work one decode may spend, charged before it is spent (BD-10), and buffers that fail as
//! an error rather than an abort.

use crate::{FormatError, Limits, Size};

/// What a decode that would pass [`Limits::max_work`] reports. Before any of that work is done.
pub const TOO_MUCH_WORK: FormatError =
    FormatError::Corrupt("an image that takes too much work to decode");

/// Units of work charged against [`Limits::max_work`]. A unit is about a nanosecond of decoding
/// on the machine the costs were measured on; `crates/formats/tests/meter.rs` holds every class
/// of input to a similar cost per unit, so the unit keeps meaning time as the code changes.
#[derive(Debug)]
pub struct Meter {
    spent: u64,
    max: u64,
}

impl Meter {
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self { spent: 0, max: limits.max_work }
    }

    /// Pays for `units` of work about to be done.
    ///
    /// # Errors
    /// [`TOO_MUCH_WORK`] when the total would pass the limit; nothing is charged then.
    pub fn charge(&mut self, units: u64) -> Result<(), FormatError> {
        let total = self.spent.checked_add(units).ok_or(TOO_MUCH_WORK)?;
        if total > self.max {
            return Err(TOO_MUCH_WORK);
        }
        self.spent = total;
        Ok(())
    }

    /// The units charged so far.
    #[must_use]
    pub fn spent(&self) -> u64 {
        self.spent
    }

    /// The units that may still be charged: the allowance a decoder that meters itself is lent.
    #[must_use]
    pub fn left(&self) -> u64 {
        self.max.saturating_sub(self.spent)
    }
}

/// `count` items of `each` units, saturating: a charge that cannot be counted is refused anyway.
#[must_use]
pub fn units(count: usize, each: u64) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(each)
}

/// A zeroed buffer of `len` bytes for an image of `size`: [`FormatError::TooLarge`] when the
/// memory cannot be had, where `vec![0; len]` would abort the process.
///
/// # Errors
/// [`FormatError::TooLarge`].
pub fn zeroed(len: usize, size: Size) -> Result<Vec<u8>, FormatError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_e| FormatError::TooLarge { width: size.width(), height: size.height() })?;
    v.resize(len, 0);
    Ok(v)
}

/// An empty buffer with room for `len` bytes, as [`zeroed`].
///
/// # Errors
/// [`FormatError::TooLarge`].
pub fn reserved(len: usize, size: Size) -> Result<Vec<u8>, FormatError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_e| FormatError::TooLarge { width: size.width(), height: size.height() })?;
    Ok(v)
}

/// Refuses an image of `size` whose `data` cannot hold it: each byte gives at most
/// `pixels_per_byte` pixels in this format, so more pixels than that are a file cut short (or a
/// header that lies), found before anything is allocated for them.
///
/// # Errors
/// [`FormatError::Truncated`].
pub fn fits(data: &[u8], size: Size, pixels_per_byte: u64) -> Result<(), FormatError> {
    let most = u64::try_from(data.len()).unwrap_or(u64::MAX).saturating_mul(pixels_per_byte);
    if size.pixels() > most {
        return Err(FormatError::Truncated);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Meter, TOO_MUCH_WORK, fits, reserved, units, zeroed};
    use crate::{FormatError, Limits, Size};

    #[test]
    fn a_charge_past_the_limit_is_refused_and_not_counted() {
        let mut m = Meter::new(Limits { max_work: 10, ..Limits::default() });
        assert_eq!(m.left(), 10);
        assert_eq!(m.charge(6), Ok(()));
        assert_eq!(m.charge(5), Err(TOO_MUCH_WORK));
        assert_eq!((m.spent(), m.left()), (6, 4));
        assert_eq!(m.charge(4), Ok(()));
        assert_eq!((m.spent(), m.left()), (10, 0));
        assert_eq!(m.charge(u64::MAX), Err(TOO_MUCH_WORK));
        assert_eq!(units(3, 7), 21);
        assert_eq!(units(usize::MAX, u64::MAX), u64::MAX);
    }

    #[test]
    fn data_too_short_for_its_pixels_is_truncated() {
        let size = Size::new(10, 10).unwrap();
        assert_eq!(fits(&[0; 25], size, 4), Ok(()));
        assert_eq!(fits(&[0; 24], size, 4), Err(FormatError::Truncated));
        assert_eq!(zeroed(3, size).unwrap(), [0, 0, 0]);
        let room = reserved(1000, size).unwrap();
        assert!(room.is_empty() && room.capacity() >= 1000);
        assert_eq!(
            reserved(usize::MAX, size),
            Err(FormatError::TooLarge { width: 10, height: 10 })
        );
        assert_eq!(zeroed(usize::MAX, size), Err(FormatError::TooLarge { width: 10, height: 10 }));
    }
}
