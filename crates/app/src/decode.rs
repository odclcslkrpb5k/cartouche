//! Probe, decode and render: the work that runs in the decode helper process (docs/plan.md §7),
//! or in a worker thread when the helper cannot be started. Panics are caught here too (ER-5);
//! the helper process additionally contains aborts, stack overflows and hangs.

use crate::config::Transparency;
use cartouche_display::FrameMemory;
use cartouche_format::{Channels, Format, ImageInfo, Limits, PixelLayout, Size};
use cartouche_pipeline::{
    Backdrop, Plan, Underlay, contain, render_background, render_image, render_pattern,
    stored_target,
};
use std::path::PathBuf;

/// What to show.
#[derive(Debug, Clone)]
pub(crate) enum Source {
    File(PathBuf),
    /// A generated test image (the gate's display tests, docs/plan.md §6).
    Pattern(Size),
}

/// The first answer: what the window must hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Probed {
    /// The image's size as shown.
    Image {
        shown: Size,
    },
    Failed(String),
}

/// Everything about the frame to render but the frame itself (which is shared memory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JobParams {
    pub(crate) plan: Plan,
    pub(crate) layout: PixelLayout,
    pub(crate) margin: [u8; 3],
    pub(crate) transparency: Transparency,
}

/// The second answer: the error that replaced the image, if any, and a note for the title.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Outcome {
    pub(crate) failed: Option<String>,
    /// Something the title should mention though the image showed (an unusable underlay).
    pub(crate) note: Option<String>,
    /// Microseconds in decode, resample, colour and write (zeros where a phase did not run).
    pub(crate) micros: [u32; 4],
}

/// Everything held between probe and render.
pub(crate) enum Loaded {
    Image { format: &'static dyn Format, data: Vec<u8>, info: ImageInfo },
    Pattern,
    Failed,
}

/// The largest underlay image Cartouche tiles (it is decoded whole, at its own size).
const UNDERLAY_LIMITS: Limits =
    Limits { max_side: 4096, max_pixels: 16_000_000, max_bytes: 64 << 20 };

/// A kind, never the path the system quoted (DP-3).
pub(crate) fn io_reason(e: &std::io::Error) -> String {
    // io::ErrorKind is non-exhaustive: everything else is one generic reason.
    let kind = e.kind();
    if kind == std::io::ErrorKind::NotFound {
        "no such file".into()
    } else if kind == std::io::ErrorKind::PermissionDenied {
        "permission denied".into()
    } else if kind == std::io::ErrorKind::IsADirectory {
        "a folder, not a file".into()
    } else {
        "the file cannot be read".into()
    }
}

/// The file's bytes, read only if it is a regular file within `max_bytes` (docs/plan.md §5):
/// `/dev/zero`, a FIFO or a huge file is refused before anything is read (M2 review: the whole
/// file was read first, so `/dev/zero` exhausted memory).
pub(crate) fn read_limited(path: &std::path::Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| io_reason(&e))?;
    let meta = file.metadata().map_err(|e| io_reason(&e))?;
    if meta.is_dir() {
        return Err("a folder, not a file".into());
    }
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes {
        return Err(format!("too large ({} MiB)", meta.len() >> 20));
    }
    // The size can change between fstat and read: read at most one byte past the limit.
    let mut data = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(max_bytes.saturating_add(1)).read_to_end(&mut data).map_err(|e| io_reason(&e))?;
    if u64::try_from(data.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err("too large".into());
    }
    Ok(data)
}

pub(crate) fn load(source: &Source) -> (Loaded, Probed) {
    match source {
        Source::Pattern(size) => (Loaded::Pattern, Probed::Image { shown: *size }),
        Source::File(path) => {
            let data = match read_limited(path, Limits::default().max_bytes) {
                Ok(d) => d,
                Err(reason) => return (Loaded::Failed, Probed::Failed(reason)),
            };
            let Some(format) = cartouche_formats::sniff(&data) else {
                return (Loaded::Failed, Probed::Failed("not an image Cartouche knows".into()));
            };
            match contain(|| format.probe(&data, Limits::default())) {
                Ok(Ok(info)) => {
                    let shown = info.display_size();
                    (Loaded::Image { format, data, info }, Probed::Image { shown })
                }
                Ok(Err(e)) => (Loaded::Failed, Probed::Failed(e.to_string())),
                Err(panicked) => (Loaded::Failed, Probed::Failed(panicked.to_string())),
            }
        }
    }
}

/// The underlay for a raster with alpha, loading an image underlay if one is configured; an
/// image that cannot be used falls back to the checker, with a note for the title.
fn underlay(transparency: &Transparency) -> (Underlay, Option<String>) {
    match transparency {
        Transparency::Checker => (Underlay::Checker, None),
        Transparency::Colour(c) => (Underlay::Colour(*c), None),
        Transparency::Image(path) => {
            let loaded = read_limited(path, UNDERLAY_LIMITS.max_bytes).and_then(|data| {
                let format =
                    cartouche_formats::sniff(&data).ok_or_else(|| "not an image".to_owned())?;
                let info = format.probe(&data, UNDERLAY_LIMITS).map_err(|e| e.to_string())?;
                let raster = format
                    .decode(&data, &info, info.stored, UNDERLAY_LIMITS)
                    .map_err(|e| e.to_string())?;
                // Tiled as it is shown in other viewers: turned by its own orientation. Its
                // colour profile is not applied yet: a backdrop, not the image (docs/plan.md §4.9).
                cartouche_pipeline::orient(&raster, info.orientation)
                    .ok_or_else(|| "the decoder returned the wrong size".to_owned())
            });
            match loaded {
                Ok(raster) => (Underlay::Image(raster), None),
                Err(reason) => (Underlay::Checker, Some(format!("transparency image: {reason}"))),
            }
        }
    }
}

/// Where the frame comes from: asked for only once the image is decoded, so the frame can be
/// mapped and its pages populated meanwhile (in the helper, on a thread of its own).
pub(crate) trait FrameSlot {
    /// The frame, or `None` if it could not be had.
    fn frame(&mut self) -> Option<&mut FrameMemory>;
}

impl FrameSlot for FrameMemory {
    fn frame(&mut self) -> Option<&mut FrameMemory> {
        Some(self)
    }
}

const NO_FRAME: &str = "the frame could not be mapped";

/// Renders the frame for `params` into the frame `slot` gives.
pub(crate) fn render(loaded: &Loaded, params: &JobParams, slot: &mut dyn FrameSlot) -> Outcome {
    let mut note = None;
    let mut micros = [0u32; 4];
    let rendered = contain(|| match loaded {
        Loaded::Pattern => {
            let frame = slot.frame().ok_or(NO_FRAME)?;
            render_pattern(params.plan, params.layout, params.margin, frame.bytes_mut())
                .map_err(|e| e.to_string())
        }
        Loaded::Image { format, data, info } => {
            let hint = stored_target(params.plan.image, info.orientation);
            let start = std::time::Instant::now();
            let raster =
                format.decode(data, info, hint, Limits::default()).map_err(|e| e.to_string())?;
            micros[0] = u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX);
            // The underlay is only resolved (an image only read) when something shows through.
            let under = if raster.channels == Channels::Rgba {
                let (under, why) = underlay(&params.transparency);
                note = why;
                under
            } else {
                Underlay::Checker
            };
            let backdrop = Backdrop { margin: params.margin, underlay: under };
            let frame = slot.frame().ok_or(NO_FRAME)?;
            render_image(
                &raster,
                info.icc.as_deref(),
                info.orientation,
                params.plan,
                params.layout,
                &backdrop,
                frame.bytes_mut(),
            )
            .map(|rendered| {
                let [resample, colour, write] = rendered.micros;
                micros[1..].copy_from_slice(&[resample, colour, write]);
            })
            .map_err(|e| e.to_string())
        }
        Loaded::Failed => Ok(()),
    });
    let failed = match rendered {
        Ok(Ok(())) => None,
        Ok(Err(reason)) => Some(reason),
        Err(panicked) => Some(panicked.to_string()),
    };
    if (failed.is_some() || matches!(loaded, Loaded::Failed))
        && let Some(frame) = slot.frame()
    {
        render_background(params.layout, params.margin, frame.bytes_mut());
    }
    Outcome { failed, note, micros }
}

#[cfg(test)]
mod tests {
    use super::read_limited;
    use std::path::Path;

    #[test]
    fn devices_folders_and_oversized_files_are_refused_before_reading() {
        assert_eq!(read_limited(Path::new("/dev/zero"), 1 << 20), Err("not a regular file".into()));
        assert_eq!(read_limited(Path::new("/"), 1 << 20), Err("a folder, not a file".into()));
        assert_eq!(
            read_limited(Path::new("/nonexistent/x.jpg"), 1 << 20),
            Err("no such file".into())
        );
        let this = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(read_limited(&this, 1 << 20).is_ok());
        assert!(read_limited(&this, 10).unwrap_err().starts_with("too large"));
    }
}
