//! How many threads a decoder may use.

use std::num::NonZeroUsize;

/// The most threads a decode uses: four measured as fast as six for JPEG, two clearly slower
/// (2026-12-20), and four the fastest for AVIF (2026-12-24). Fewer when the machine has fewer.
const MAX_THREADS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(3);

/// The threads a decoder that takes a number of them is given.
#[expect(
    clippy::disallowed_methods,
    reason = "the core count sizes our decoders' threads (owner, 2026-12-20 and 2026-12-24; plan §11)"
)]
#[must_use]
pub fn threads() -> NonZeroUsize {
    std::thread::available_parallelism().map_or(NonZeroUsize::MIN, |n| n.min(MAX_THREADS))
}

#[cfg(test)]
mod tests {
    #[test]
    fn at_most_four_threads_are_used() {
        #[expect(clippy::disallowed_methods, reason = "the test checks threads() against it")]
        let cores = std::thread::available_parallelism().unwrap().get();
        assert_eq!(super::threads().get(), cores.min(4));
    }
}
