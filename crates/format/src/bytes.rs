//! A bounds-checked reader over a file's bytes, for the decoders this project writes itself
//! (docs/plan.md §5, M3). Every read past the end is [`FormatError::Truncated`], never a panic.

use crate::FormatError;

/// A position in a byte slice; reads advance it.
#[derive(Clone, Debug)]
pub struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// The reader at `pos` (a file offset from a header).
    ///
    /// # Errors
    /// [`FormatError::Truncated`] if `pos` is past the end.
    pub fn at(data: &'a [u8], pos: usize) -> Result<Self, FormatError> {
        if pos > data.len() {
            return Err(FormatError::Truncated);
        }
        Ok(Self { data, pos })
    }

    #[must_use]
    pub fn position(&self) -> usize {
        self.pos
    }

    #[must_use]
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// The next `n` bytes.
    ///
    /// # Errors
    /// [`FormatError::Truncated`] if fewer remain.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], FormatError> {
        let end = self.pos.checked_add(n).ok_or(FormatError::Truncated)?;
        let bytes = self.data.get(self.pos..end).ok_or(FormatError::Truncated)?;
        self.pos = end;
        Ok(bytes)
    }

    /// Skips `n` bytes.
    ///
    /// # Errors
    /// [`FormatError::Truncated`] if fewer remain.
    pub fn skip(&mut self, n: usize) -> Result<(), FormatError> {
        self.take(n).map(|_skipped| ())
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], FormatError> {
        self.take(N)?.try_into().map_err(|_e| FormatError::Truncated)
    }

    /// # Errors
    /// [`FormatError::Truncated`] at the end.
    pub fn u8(&mut self) -> Result<u8, FormatError> {
        self.array::<1>().map(|[b]| b)
    }

    /// # Errors
    /// [`FormatError::Truncated`] at the end.
    pub fn u16_le(&mut self) -> Result<u16, FormatError> {
        self.array().map(u16::from_le_bytes)
    }

    /// # Errors
    /// [`FormatError::Truncated`] at the end.
    pub fn u16_be(&mut self) -> Result<u16, FormatError> {
        self.array().map(u16::from_be_bytes)
    }

    /// # Errors
    /// [`FormatError::Truncated`] at the end.
    pub fn u32_le(&mut self) -> Result<u32, FormatError> {
        self.array().map(u32::from_le_bytes)
    }

    /// # Errors
    /// [`FormatError::Truncated`] at the end.
    pub fn u32_be(&mut self) -> Result<u32, FormatError> {
        self.array().map(u32::from_be_bytes)
    }

    /// # Errors
    /// [`FormatError::Truncated`] at the end.
    pub fn i32_le(&mut self) -> Result<i32, FormatError> {
        self.array().map(i32::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::ByteReader;
    use crate::FormatError;

    #[test]
    fn reads_advance_and_the_end_is_truncation_not_a_panic() {
        let mut r = ByteReader::new(&[1, 2, 3, 4, 5, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(r.u8(), Ok(1));
        assert_eq!(r.u16_le(), Ok(0x0302));
        assert_eq!(r.u16_be(), Ok(0x0405));
        assert_eq!(r.position(), 5);
        assert_eq!(r.i32_le(), Ok(-1));
        assert_eq!(r.remaining(), 0);
        assert_eq!(r.u8(), Err(FormatError::Truncated));
        assert_eq!(r.take(usize::MAX), Err(FormatError::Truncated));
        let mut b = ByteReader::new(&[0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(b.u32_be(), Ok(0x0102));
        assert_eq!(b.u32_le(), Ok(0x0605_0403));
        assert!(ByteReader::at(&[0; 4], 5).is_err());
        assert_eq!(ByteReader::at(&[0; 4], 4).map(|r| r.remaining()), Ok(0));
    }
}
