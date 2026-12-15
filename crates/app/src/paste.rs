//! Pasting an image (docs/plan.md §4.8): which clipboard formats are taken, and holding the
//! pasted bytes where the decode helper can read them like a file.

use cartouche_display::FrameMemory;
use cartouche_format::Limits;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::PathBuf;

/// The most a paste may bring: the largest file Cartouche opens (data from outside, BD-1).
pub(crate) fn max_bytes() -> usize {
    usize::try_from(Limits::default().max_bytes).unwrap_or(usize::MAX)
}

/// The clipboard formats taken, best first: `image/png`, then every other type the registry
/// decodes.
pub(crate) fn formats() -> Vec<&'static str> {
    let mut out = vec!["image/png"];
    for format in cartouche_formats::ALL {
        for mime in format.mime_types() {
            if !out.contains(mime) {
                out.push(mime);
            }
        }
    }
    out
}

/// Pasted bytes, held in a sealed memfd for as long as the image may be decoded again (a resize,
/// a copy): the helper opens it by its `/proc` path, so no temporary file is written.
#[derive(Debug)]
pub(crate) struct Held {
    _memory: FrameMemory,
    fd: OwnedFd,
}

impl Held {
    /// Holds `data` (not empty).
    ///
    /// # Errors
    /// The memfd cannot be made.
    pub(crate) fn new(data: &[u8]) -> std::io::Result<Self> {
        let (mut memory, fd) = FrameMemory::new(data.len())?;
        memory.bytes_mut().copy_from_slice(data);
        Ok(Self { _memory: memory, fd })
    }

    /// The path the decode helper reads it by.
    pub(crate) fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/{}/fd/{}", std::process::id(), self.fd.as_raw_fd()))
    }
}

#[cfg(test)]
mod tests {
    use super::{Held, formats};

    #[test]
    fn png_comes_first_and_every_registered_type_is_taken() {
        let f = formats();
        assert_eq!(f.first(), Some(&"image/png"));
        assert!(f.contains(&"image/jpeg") && f.contains(&"image/webp"));
        assert_eq!(f.iter().filter(|m| **m == "image/png").count(), 1);
    }

    #[test]
    fn held_bytes_read_back_by_their_path() {
        let held = Held::new(b"some image bytes").unwrap();
        assert_eq!(std::fs::read(held.path()).unwrap(), b"some image bytes");
        let meta = std::fs::metadata(held.path()).unwrap();
        assert!(meta.is_file(), "the decoder takes it as a regular file");
    }
}
