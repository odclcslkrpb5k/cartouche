//! The format registry (docs/plan.md §3): the only crate that depends on every format crate.
//! Adding a format is one crate, one line in [`ALL`], and a fixtures directory; the conformance
//! suite in `tests/` then runs against it, and tools/check-structure refuses a `format-*` crate
//! missing from here.
#![deny(unused_crate_dependencies)]

use cartouche_format::Format;

/// Every format, strongest magic first.
pub static ALL: &[&dyn Format] = &[&cartouche_format_png::Png, &cartouche_format_jpeg::Jpeg];

/// The format whose magic `head` starts with, by content alone (docs/plan.md §5).
#[must_use]
pub fn sniff(head: &[u8]) -> Option<&'static dyn Format> {
    ALL.iter().copied().find(|f| f.magic().matches(head))
}

/// Every MIME type Cartouche opens, for the desktop file (checked against it in M7).
#[must_use]
pub fn mime_types() -> Vec<&'static str> {
    ALL.iter().flat_map(|f| f.mime_types().iter().copied()).collect()
}

// The conformance suite in tests/ uses proptest (mutated fixtures); unit tests see
// dev-dependencies too.
#[cfg(test)]
use proptest as _;

#[cfg(test)]
mod tests {
    use super::{ALL, mime_types, sniff};
    use cartouche_format::Format;

    #[test]
    fn sniffing_is_by_content() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nrest").map(Format::name), Some("png"));
        assert_eq!(sniff(b"\xff\xd8\xff\xe0rest").map(Format::name), Some("jpeg"));
        assert!(sniff(b"GIF89a").is_none());
        assert!(sniff(b"").is_none());
    }

    #[test]
    fn names_are_unique_and_mime_types_listed() {
        let mut names: Vec<_> = ALL.iter().map(|f| f.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
        assert!(mime_types().contains(&"image/jpeg"));
        assert!(mime_types().contains(&"image/png"));
    }
}
