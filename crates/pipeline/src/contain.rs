//! The worker boundary (docs/plan.md §7, "Panics and containment"; ER-5).
//!
//! A panic inside a decoder fails that one image, not the viewer. What this does *not* contain,
//! by Rust's design: an allocation failure (abort), a stack overflow, a panic while already
//! unwinding (abort, exit 134), and a decoder that never returns. crates/cp3 proves each
//! behaviour against the release profile.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// A panic was caught at the worker boundary. Deliberately carries nothing from the panic: a
/// foreign payload may quote file contents or paths, which must not reach stderr (DP-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panicked;

impl fmt::Display for Panicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the decoder panicked")
    }
}

impl std::error::Error for Panicked {}

/// Runs `work`, turning a panic in it into `Err(Panicked)`.
///
/// `AssertUnwindSafe` holds because a worker shares no state with the main thread except through
/// channels (docs/plan.md §4.7): whatever `work` left half-done is dropped with it.
///
/// # Errors
/// [`Panicked`] if `work` panicked.
pub fn contain<T>(work: impl FnOnce() -> T) -> Result<T, Panicked> {
    catch_unwind(AssertUnwindSafe(work)).map_err(|payload| {
        drop(payload);
        Panicked
    })
}

#[cfg(test)]
mod tests {
    use super::{Panicked, contain};

    #[test]
    fn a_result_passes_through_and_a_panic_says_so() {
        assert_eq!(contain(|| 5), Ok(5));
        assert_eq!(Panicked.to_string(), "the decoder panicked");
    }

    #[test]
    fn a_result_passes_through() {
        assert_eq!(contain(|| 7), Ok(7));
    }

    #[test]
    fn a_panic_becomes_an_error() {
        let got: Result<u8, Panicked> = contain(|| panic!("planted decoder bug"));
        assert_eq!(got, Err(Panicked));
    }
}
