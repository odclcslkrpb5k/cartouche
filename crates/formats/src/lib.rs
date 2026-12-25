//! The format registry (docs/plan.md §3): the only crate that depends on every format crate.
//! Adding a format is one crate, one line in [`ALL`], and a fixtures directory; the conformance
//! suite in `tests/` then runs against it, and tools/check-structure refuses a `format-*` crate
//! missing from here.
#![deny(unused_crate_dependencies)]

use cartouche_format::Format;

/// Every format, strongest magic first.
pub static ALL: &[&dyn Format] = &[
    // Strong magic.
    &cartouche_format_png::Png,
    &cartouche_format_jpeg::Jpeg,
    &cartouche_format_qoi::Qoi,
    &cartouche_format_gif::Gif,
    &cartouche_format_psd::Psd,
    &cartouche_format_xcf::Xcf,
    // Content checks.
    &cartouche_format_webp::Webp,
    &cartouche_format_avif::Avif,
    #[cfg(feature = "heic")]
    &cartouche_format_heic::Heic,
    &cartouche_format_jxl::Jxl,
    // Before TIFF, which many raw files are by their form.
    &cartouche_format_raw::Raw,
    &cartouche_format_tiff::Tiff,
    &cartouche_format_svg::Svg,
    &cartouche_format_bmp::Bmp,
    &cartouche_format_ico::Ico,
    &cartouche_format_pnm::Pnm,
    // By extension only.
    &cartouche_format_tga::Tga,
];

/// The format of `head`, by content alone (docs/plan.md §5): strong magic, then content checks.
/// A format without magic (TGA) is never found this way; see [`sniff_named`].
#[must_use]
pub fn sniff(head: &[u8]) -> Option<&'static dyn Format> {
    sniff_named(head, None)
}

/// The format of `head`, also trying formats known only by `extension` (lower case, no dot)
/// when no content matches. Strongest evidence wins: [`ALL`] is ordered by [`Magic::rank`],
/// which a test holds.
///
/// [`Magic::rank`]: cartouche_format::Magic::rank
#[must_use]
pub fn sniff_named(head: &[u8], extension: Option<&str>) -> Option<&'static dyn Format> {
    ALL.iter().copied().find(|f| f.magic().matches_named(head, extension))
}

/// The extension of `path`, lower case, for [`sniff_named`].
#[must_use]
pub fn extension_of(path: &std::path::Path) -> Option<String> {
    path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
}

/// Every MIME type this build opens (`cartouche --mime-types`, which the desktop file is made from).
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
        assert_eq!(sniff(b"GIF89a").map(Format::name), Some("gif"));
        assert!(sniff(b"RIFF\0\0\0\0WAVE").is_none());
        assert!(sniff(b"").is_none());
    }

    #[test]
    fn the_registry_is_ordered_strongest_magic_first() {
        let ranks: Vec<u8> = ALL.iter().map(|f| f.magic().rank()).collect();
        assert!(ranks.is_sorted(), "{ranks:?}");
    }

    #[test]
    fn every_format_lists_its_mime_types() {
        // The desktop file is made from these (install.sh): a change here is a change there.
        let listed: Vec<(&str, &[&str])> = ALL.iter().map(|f| (f.name(), f.mime_types())).collect();
        let want: &[(&str, &[&str])] = &[
            ("png", &["image/png", "image/apng"]),
            ("jpeg", &["image/jpeg"]),
            ("qoi", &["image/qoi", "image/x-qoi"]),
            ("gif", &["image/gif"]),
            ("psd", &["image/vnd.adobe.photoshop"]),
            ("xcf", &["image/x-xcf"]),
            ("webp", &["image/webp"]),
            ("avif", &["image/avif"]),
            #[cfg(feature = "heic")]
            ("heic", &["image/heic", "image/heif"]),
            ("jxl", &["image/jxl"]),
            (
                "raw",
                &[
                    "image/x-adobe-dng",
                    "image/x-canon-cr2",
                    "image/x-canon-cr3",
                    "image/x-canon-crw",
                    "image/x-fuji-raf",
                    "image/x-nikon-nef",
                    "image/x-nikon-nrw",
                    "image/x-olympus-orf",
                    "image/x-panasonic-rw2",
                    "image/x-pentax-pef",
                    "image/x-samsung-srw",
                    "image/x-sony-arw",
                    "image/x-sony-sr2",
                ],
            ),
            ("tiff", &["image/tiff"]),
            ("svg", &["image/svg+xml", "image/svg+xml-compressed"]),
            ("bmp", &["image/bmp", "image/x-bmp", "image/x-ms-bmp"]),
            ("ico", &["image/vnd.microsoft.icon", "image/x-icon", "image/x-win-bitmap"]),
            (
                "pnm",
                &[
                    "image/x-portable-anymap",
                    "image/x-portable-bitmap",
                    "image/x-portable-graymap",
                    "image/x-portable-pixmap",
                    "image/x-portable-arbitrarymap",
                ],
            ),
            ("tga", &["image/x-tga", "image/x-targa"]),
        ];
        assert_eq!(listed, want);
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
