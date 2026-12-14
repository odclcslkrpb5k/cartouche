//! Probe, decode and render: the work that runs in the decode helper process (docs/plan.md §7),
//! or in a worker thread when the helper cannot be started. Panics are caught here too (ER-5);
//! the helper process additionally contains aborts, stack overflows and hangs.

use crate::config::Transparency;
use cartouche_display::FrameMemory;
use cartouche_format::{
    Channels, Format, ImageInfo, Limits, Orientation, PixelLayout, Raster, Size,
};
use cartouche_pipeline::{
    Backdrop, Plan, Pyramid, RenderError, Rendered, Underlay, Viewport, contain, render_image,
    render_pattern, render_tiled, render_view, stored_target,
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
    /// The view transform from the keys (`m`, `v`, `r`, `R`), applied after the file's own
    /// orientation (docs/plan.md §4.5).
    pub(crate) view: Orientation,
    /// A drag step (owner, §11): render from the cached raster even if it is smaller than the
    /// target, rather than decode again; a later render without it sharpens.
    pub(crate) fast: bool,
    /// A zoomed view (docs/plan.md §4.5): the image's displayed size at this zoom and where its
    /// top-left sits in the window. `None`: the image fitted, centred, as `plan` says.
    pub(crate) viewport: Option<Viewport>,
    /// Tiled at 1:1 from the window's top-left (docs/plan.md §4.5); `viewport` is then unused.
    pub(crate) tiled: bool,
}

/// The second answer: the error that replaced the image, if any, and a note for the title.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Outcome {
    pub(crate) failed: Option<String>,
    /// Something the title should mention though the image showed (an unusable underlay).
    pub(crate) note: Option<String>,
    /// Microseconds in decode, resample, colour and write (zeros where a phase did not run).
    pub(crate) micros: [u32; 4],
    /// Drawn from a cached raster smaller than the target (a fast render): soft until redone.
    pub(crate) soft: bool,
}

/// Everything held between probe and render.
pub(crate) enum Loaded {
    Image {
        format: &'static dyn Format,
        data: Vec<u8>,
        info: ImageInfo,
        /// The last decoded raster (stored axes): a later render reuses it when it covers the new
        /// target, so a flip or rotation re-renders without decoding again (docs/plan.md §4.5).
        /// The decoded raster with its halvings, kept for the renders after the first.
        cache: Option<Box<Pyramid>>,
        /// The transparency underlay, once resolved, and why it fell back if it did.
        under: Option<(Underlay, Option<String>)>,
    },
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
            let extension = cartouche_formats::extension_of(path);
            let Some(format) = cartouche_formats::sniff_named(&data, extension.as_deref()) else {
                return (Loaded::Failed, Probed::Failed("not an image Cartouche knows".into()));
            };
            match contain(|| format.probe(&data, Limits::default())) {
                Ok(Ok(info)) => {
                    let shown = info.display_size();
                    let image = Loaded::Image { format, data, info, cache: None, under: None };
                    (image, Probed::Image { shown })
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
                let extension = cartouche_formats::extension_of(path);
                let format = cartouche_formats::sniff_named(&data, extension.as_deref())
                    .ok_or_else(|| "not an image".to_owned())?;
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

/// The image drawn as `params` says: tiled, a zoomed viewport, or fitted and centred.
fn draw(
    raster: &Raster,
    icc: Option<&[u8]>,
    orientation: Orientation,
    params: &JobParams,
    backdrop: &Backdrop,
    frame: &mut [u8],
) -> Result<Rendered, RenderError> {
    let (window, layout) = (params.plan.window, params.layout);
    match params.viewport {
        _ if params.tiled => {
            render_tiled(raster, icc, orientation, window, layout, backdrop, frame)
        }
        Some(view) => render_view(raster, icc, orientation, window, view, layout, backdrop, frame),
        None => render_image(raster, icc, orientation, params.plan, layout, backdrop, frame),
    }
}

/// Renders the frame for `params` into the frame `slot` gives.
pub(crate) fn render(loaded: &mut Loaded, params: &JobParams, slot: &mut dyn FrameSlot) -> Outcome {
    let failed_load = matches!(loaded, Loaded::Failed);
    let mut note = None;
    let mut micros = [0u32; 4];
    let mut soft = false;
    let rendered = contain(|| match loaded {
        Loaded::Pattern => {
            let frame = slot.frame().ok_or(NO_FRAME)?;
            let start = std::time::Instant::now();
            let drawn =
                render_pattern(params.plan, params.layout, params.margin, frame.bytes_mut());
            micros[3] = u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX);
            drawn.map_err(|e| e.to_string())
        }
        Loaded::Image { format, data, info, cache, under } => {
            let orientation = info.orientation.then(params.view);
            // A zoomed view needs the raster at its zoomed size, never above full resolution;
            // tiles are at full resolution.
            let full = orientation.display_size(info.stored);
            let zoomed = params.viewport.map_or(params.plan.image, |v| {
                Size::new(v.image.width().min(full.width()), v.image.height().min(full.height()))
                    .unwrap_or(full)
            });
            let wanted = if params.tiled { full } else { zoomed };
            let hint = stored_target(wanted, orientation);
            let (sw, sh) = (info.stored.width(), info.stored.height());
            let covers = |r: &Raster| {
                r.size.width() >= hint.width().min(sw) && r.size.height() >= hint.height().min(sh)
            };
            let mut fresh = false;
            let mut pyramid = match cache.take() {
                Some(p) if covers(p.base()) => p,
                Some(p) if params.fast => {
                    soft = true;
                    p
                }
                _ => {
                    let start = std::time::Instant::now();
                    let r = format
                        .decode(data, info, hint, Limits::default())
                        .map_err(|e| e.to_string())?;
                    micros[0] = u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX);
                    // Just decoded: drawn from as it is. Halving it first would add to the
                    // first frame's time (goal 1); later renders reduce from the levels.
                    fresh = true;
                    Box::new(Pyramid::new(r))
                }
            };
            // A reduction starts from the smallest level that covers the target (plan §4.5).
            let raster = if fresh { pyramid.base() } else { pyramid.level_for(hint) };
            // The underlay is only resolved (an image only read) when something shows through.
            let underlay_now = if raster.channels == Channels::Rgba {
                let (u, why) = under.get_or_insert_with(|| underlay(&params.transparency));
                note.clone_from(why);
                u.clone()
            } else {
                Underlay::Checker
            };
            let backdrop = Backdrop { margin: params.margin, underlay: underlay_now };
            let frame = slot.frame().ok_or(NO_FRAME)?;
            let icc = info.icc.as_deref();
            let drawn = draw(raster, icc, orientation, params, &backdrop, frame.bytes_mut())
                .map(|rendered| {
                    let [resample, colour, write] = rendered.micros;
                    micros[1..].copy_from_slice(&[resample, colour, write]);
                })
                .map_err(|e| e.to_string());
            *cache = Some(pyramid);
            drawn
        }
        Loaded::Failed => Ok(()),
    });
    let failed = match rendered {
        Ok(Ok(())) => None,
        Ok(Err(reason)) => Some(reason),
        Err(panicked) => Some(panicked.to_string()),
    };
    if (failed.is_some() || failed_load)
        && let Some(frame) = slot.frame()
    {
        crate::logo::render(params.layout, params.margin, params.plan.window, frame.bytes_mut());
    }
    Outcome { failed, note, micros, soft }
}

#[cfg(test)]
mod tests {
    use super::read_limited;
    use cartouche_format::Orientation;
    use std::path::Path;

    #[test]
    fn an_svgs_text_is_drawn_through_the_whole_decode() {
        use super::{JobParams, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::PixelLayout;
        use cartouche_pipeline::Plan;
        let svg = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/edge/with-text.svg");
        let (mut loaded, probed) = load(&Source::File(svg));
        let super::Probed::Image { shown } = probed else { panic!("the SVG probes") };
        let params = JobParams {
            plan: Plan { window: shown, image: shown },
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Checker,
            view: Orientation::Identity,
            fast: false,
            viewport: None,
            tiled: false,
        };
        let (mut frame, _fd) =
            FrameMemory::new(usize::try_from(shown.pixels() * 4).unwrap()).unwrap();
        let outcome = render(&mut loaded, &params, &mut frame);
        assert_eq!((outcome.failed, outcome.note), (None, None));
        // White ground, black text: some pixels are dark.
        let dark = frame.bytes_mut().as_chunks::<4>().0.iter().filter(|p| p[1] < 64).count();
        assert!(dark > 20, "only {dark} dark pixels: was the text drawn?");
    }

    #[test]
    fn the_first_frame_never_halves_and_a_later_reduction_draws_from_a_level() {
        use super::{JobParams, Loaded, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::{PixelLayout, Size};
        use cartouche_pipeline::{Plan, Viewport};
        let png =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/large/large.png");
        let (mut loaded, _probed) = load(&Source::File(png));
        let window = Size::new(400, 300).unwrap();
        let params = |viewport: Option<Viewport>| JobParams {
            plan: Plan { window, image: window },
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Checker,
            view: Orientation::Identity,
            fast: false,
            viewport,
            tiled: false,
        };
        let halvings = |l: &Loaded| {
            let Loaded::Image { cache: Some(p), .. } = l else {
                panic!("an image, with its pyramid")
            };
            p.bytes() - p.base().pixels.len()
        };
        let (mut frame, _fd) = FrameMemory::new(400 * 300 * 4).unwrap();
        // The first frame: 4000x3000 fitted to 400x300, drawn from the fresh decode alone.
        assert_eq!(render(&mut loaded, &params(None), &mut frame).failed, None);
        assert_eq!(halvings(&loaded), 0, "the first frame paid for halving");
        let first = frame.bytes_mut().to_vec();
        // The same view again, now a later render: drawn from a level (2000x1500 down to 500x375),
        // and close to the first frame (a box-filtered start, then Lanczos).
        let view = Viewport { image: window, origin: (0, 0) };
        assert_eq!(render(&mut loaded, &params(Some(view)), &mut frame).failed, None);
        assert!(halvings(&loaded) > 0, "a 10% view drew from the full raster");
        let diff: u64 = first
            .iter()
            .zip(frame.bytes_mut().iter())
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean_milli = diff * 1000 / u64::try_from(first.len()).unwrap();
        assert!(mean_milli <= 1500, "level and base frames differ by {mean_milli}/1000 a channel");
    }

    #[test]
    fn a_zoom_to_actual_size_decodes_the_jpeg_at_full_resolution() {
        use super::{JobParams, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::{PixelLayout, Size};
        use cartouche_pipeline::{Plan, Viewport};
        let jpeg = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/jpeg/baseline-444.jpg");
        let params = |plan: Plan, viewport: Option<Viewport>| JobParams {
            plan,
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Checker,
            view: Orientation::Identity,
            fast: false,
            viewport,
            tiled: false,
        };
        let frame_for = |size: Size| FrameMemory::new(usize::try_from(size.pixels() * 4).unwrap());
        // The reference: the whole image at its own size, from a fresh load.
        let (mut fresh, probed) = load(&Source::File(jpeg.clone()));
        let super::Probed::Image { shown: full } = probed else { panic!("the fixture probes") };
        let (mut whole, _fd) = frame_for(full).unwrap();
        render(&mut fresh, &params(Plan { window: full, image: full }, None), &mut whole);
        // Fitted to a window a quarter its size first (a DCT-scaled decode), then 100% there.
        let (mut loaded, _probed) = load(&Source::File(jpeg));
        let window = Size::new(16, 12).unwrap();
        let (mut frame, _fd) = frame_for(window).unwrap();
        render(&mut loaded, &params(Plan { window, image: window }, None), &mut frame);
        let view = Viewport { image: full, origin: (-20, -10) };
        let outcome =
            render(&mut loaded, &params(Plan { window, image: full }, Some(view)), &mut frame);
        assert_eq!(outcome.failed, None);
        let whole = whole.bytes_mut().as_chunks::<4>().0.to_vec();
        for (i, px) in frame.bytes_mut().as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % 16, i / 16);
            assert_eq!(*px, whole[(y + 10) * 64 + x + 20], "({x},{y})");
        }
    }

    #[test]
    fn an_opaque_image_never_reads_the_transparency_image() {
        use super::{JobParams, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::PixelLayout;
        use cartouche_pipeline::Plan;
        let png =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/png/rgb8.png");
        let (mut loaded, probed) = load(&Source::File(png));
        let super::Probed::Image { shown } = probed else { panic!("the fixture probes") };
        let params = JobParams {
            plan: Plan { window: shown, image: shown },
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Image("/nonexistent/tile.png".into()),
            view: Orientation::Identity,
            fast: false,
            viewport: None,
            tiled: false,
        };
        let (mut frame, _fd) =
            FrameMemory::new(usize::try_from(shown.pixels() * 4).unwrap()).unwrap();
        let outcome = render(&mut loaded, &params, &mut frame);
        assert_eq!(outcome, super::Outcome { micros: outcome.micros, ..super::Outcome::default() });
    }

    #[test]
    fn a_file_exactly_at_the_limit_is_read_and_one_byte_over_is_not() {
        let this = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let len = std::fs::metadata(&this).unwrap().len();
        assert_eq!(u64::try_from(read_limited(&this, len).unwrap().len()).unwrap(), len);
        assert!(read_limited(&this, len - 1).is_err());
    }

    #[test]
    fn io_errors_are_named_by_kind_never_by_path() {
        use super::io_reason;
        use std::io::{Error, ErrorKind};
        assert_eq!(io_reason(&Error::from(ErrorKind::NotFound)), "no such file");
        assert_eq!(io_reason(&Error::from(ErrorKind::PermissionDenied)), "permission denied");
        assert_eq!(io_reason(&Error::from(ErrorKind::IsADirectory)), "a folder, not a file");
        assert_eq!(io_reason(&Error::other("/secret/path")), "the file cannot be read");
    }

    #[test]
    fn each_transparency_choice_gives_its_underlay() {
        use super::underlay;
        use crate::config::Transparency;
        use cartouche_pipeline::Underlay;
        assert_eq!(underlay(&Transparency::Checker), (Underlay::Checker, None));
        assert_eq!(underlay(&Transparency::Colour([1, 2, 3])), (Underlay::Colour([1, 2, 3]), None));
        let (fallback, note) = underlay(&Transparency::Image("/nonexistent/tile.png".into()));
        assert_eq!(fallback, Underlay::Checker);
        assert_eq!(note.as_deref(), Some("transparency image: no such file"));
        let tile =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/png/rgb8.png");
        let (image, note) = underlay(&Transparency::Image(tile));
        assert!(matches!(image, Underlay::Image(_)) && note.is_none());
    }

    #[test]
    fn a_failed_load_renders_the_background() {
        use super::{JobParams, Loaded, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::{PixelLayout, Size};
        use cartouche_pipeline::Plan;
        let s = Size::new(4, 2).unwrap();
        let params = JobParams {
            plan: Plan { window: s, image: s },
            layout: PixelLayout::Bgrx,
            margin: [1, 2, 3],
            transparency: Transparency::Checker,
            view: Orientation::Identity,
            fast: false,
            viewport: None,
            tiled: false,
        };
        let (mut frame, _fd) = FrameMemory::new(4 * 2 * 4).unwrap();
        frame.bytes_mut().fill(0xab);
        let outcome = render(&mut Loaded::Failed, &params, &mut frame);
        assert_eq!(outcome.failed, None, "the probe already said why");
        assert!(frame.bytes_mut().chunks(4).all(|px| px == [3, 2, 1, 0xff]));
    }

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
