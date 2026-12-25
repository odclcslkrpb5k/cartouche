//! Animation (docs/plan.md §5): a format that animates yields its frames composed in full on the
//! canvas, in order, with their delays, and says how many passes to play.

use crate::{FormatError, Raster};

/// One frame of an animation: the whole canvas as it shows, and how long it shows. Its raster is of the
/// canvas's size, or of its shape in another: some files store some frames smaller. It is drawn in the
/// same place all the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub raster: Raster,
    /// Milliseconds, after [`clamp_delay`].
    pub delay_ms: u32,
}

/// How many times the animation plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passes {
    Forever,
    /// In all, the first included (at least 1).
    Times(u32),
}

/// A delay as browsers play it: 10 ms or less is 100 ms (a file asking for "as fast as you
/// can" gets a tenth of a second); 20 ms stays 20 ms.
#[must_use]
pub fn clamp_delay(ms: u32) -> u32 {
    if ms <= 10 { 100 } else { ms }
}

/// An animation being played: its frames, composed, one pass at a time.
pub trait Animation: Send {
    /// The next frame of this pass, or `None` when the pass is over.
    ///
    /// # Errors
    /// Why the next frame cannot be shown.
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError>;
    /// Starts the pass again from the first frame.
    ///
    /// # Errors
    /// Why the file cannot be read again.
    fn restart(&mut self) -> Result<(), FormatError>;
    fn passes(&self) -> Passes;
}

#[cfg(test)]
mod tests {
    use super::clamp_delay;

    #[test]
    fn delays_of_ten_ms_or_less_are_a_tenth_of_a_second() {
        assert_eq!(clamp_delay(0), 100);
        assert_eq!(clamp_delay(10), 100);
        assert_eq!(clamp_delay(11), 11);
        assert_eq!(clamp_delay(20), 20);
        assert_eq!(clamp_delay(1000), 1000);
    }
}
