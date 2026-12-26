//! Probe, decode and render: the work that runs in the decode helper process (docs/plan.md §7),
//! or in a worker thread when the helper cannot be started. Panics are caught here too (ER-5);
//! the helper process additionally contains aborts, stack overflows and hangs.

use crate::animated::{Animated, HELD_BYTES};
use crate::config::Transparency;
use cartouche_display::FrameMemory;
use cartouche_format::{
    Channels, Extent, Format, ImageInfo, Limits, Orientation, PixelLayout, Raster, Size,
};
use cartouche_pipeline::{
    Backdrop, Plan, Pyramid, RenderError, Rendered, Underlay, Viewport, contain, render_image,
    render_pattern, render_tiled, render_view, stored_target,
};
use std::path::PathBuf;
use std::sync::Arc;

/// What to show.
#[derive(Debug, Clone)]
pub(crate) enum Source {
    File(PathBuf),
    /// A generated test image (the gate's display tests, docs/plan.md §6).
    Pattern(Size),
    /// No file given: the window opens on the logo, and the title says so (owner, M7).
    Nothing,
    /// Nothing to show, and why (`--from-clipboard` with no image on the clipboard).
    Refused(String),
}

/// The first answer: what the window must hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Probed {
    /// The image's size as shown, whether it animates, and the most memory its decode takes, in
    /// bytes a pixel ([`Format::peak_bytes_a_pixel`]).
    Image {
        shown: Size,
        animated: bool,
        pixel_bytes: u8,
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
    /// For an animation, the frame to draw (wrapping past the end of a pass); `None` draws the
    /// image as a still.
    pub(crate) frame: Option<u32>,
}

/// The animation frame a render drew: its index in the pass (after wrapping), how long it
/// shows, and the frames in a pass once one pass has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameInfo {
    pub(crate) index: u32,
    pub(crate) delay_ms: u32,
    pub(crate) count: Option<u32>,
    /// Passes in all; 0 plays forever.
    pub(crate) passes: u32,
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
    /// The animation frame drawn, when one was asked for.
    pub(crate) frame: Option<FrameInfo>,
}

/// Forgets an animation whose first frame cannot be shown, so that the file is shown as a still: AVIF
/// has a picture besides its film, and a still is what is shown of one that cannot be set up.
fn still_if_it_cannot_play(loaded: &mut Loaded, frame: Option<u32>) {
    let (Loaded::Image { animated, .. }, Some(n)) = (loaded, frame) else { return };
    // (What it draws is kept for the render that follows.)
    let fails = animated.as_deref_mut().is_some_and(|own| {
        own.at_the_start() && !matches!(contain(|| own.frame(n).is_ok()), Ok(true))
    });
    if fails {
        *animated = None;
    }
}

/// Everything held between probe and render.
pub(crate) enum Loaded {
    Image {
        format: &'static dyn Format,
        /// The file, shared with its animation if it has one.
        data: Arc<[u8]>,
        info: ImageInfo,
        /// The last decoded raster (stored axes): a later render reuses it when it covers the new
        /// target, so a flip or rotation re-renders without decoding again (docs/plan.md §4.5).
        /// The decoded raster with its halvings, kept for the renders after the first.
        cache: Option<Box<Pyramid>>,
        /// The transparency underlay, once resolved, and why it fell back if it did.
        under: Option<(Underlay, Option<String>)>,
        /// The animation, if the file is one.
        animated: Option<Box<Animated>>,
    },
    Pattern,
    Failed,
}

/// The largest underlay image Cartouche tiles (it is decoded whole, at its own size).
const UNDERLAY_LIMITS: Limits =
    Limits { max_side: 4096, max_pixels: 16_000_000, max_bytes: 64 << 20, max_work: 1 << 34 };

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
        Source::Pattern(size) => {
            (Loaded::Pattern, Probed::Image { shown: *size, animated: false, pixel_bytes: 0 })
        }
        Source::Nothing => (Loaded::Failed, Probed::Failed("nothing to show".into())),
        Source::Refused(why) => (Loaded::Failed, Probed::Failed(why.clone())),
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
                    let data: Arc<[u8]> = data.into();
                    // Headers only: an animation reads its frames when they are drawn. One that
                    // cannot be set up is shown as a still.
                    let animated =
                        contain(|| format.animation(Arc::clone(&data), &info, Limits::default()))
                            .ok()
                            .and_then(Result::ok)
                            .flatten()
                            .map(|anim| Box::new(Animated::new(anim, HELD_BYTES)));
                    let probed = Probed::Image {
                        shown,
                        animated: animated.is_some(),
                        pixel_bytes: format.peak_bytes_a_pixel(animated.is_some()),
                    };
                    let image =
                        Loaded::Image { format, data, info, cache: None, under: None, animated };
                    (image, probed)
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

// The title's note for a damaged file whose readable part is showing (owner, 2026-12-21).
const DAMAGED: &str = "damaged, shown in part";
// And for a drawing with something left out, in a file that may be sound.
const LEFT_OUT: &str = "shown in part";
// And for a picture the file carries of itself: a camera's in its raw file, Photoshop's thumbnail.
const PREVIEW: &str = "preview";

// And for inks shown without their profile: near, and not right (owner, 2026-12-24).
const APPROXIMATE: &str = "approximate colors";

/// The title's notes for a raster: that it is not the whole image, that its colours are not right,
/// then `note`.
fn notes(raster: &Raster, note: Option<&str>) -> Option<String> {
    let part = match raster.extent {
        Extent::Whole => None,
        Extent::Damaged => Some(DAMAGED),
        Extent::LeftOut => Some(LEFT_OUT),
        Extent::Preview => Some(PREVIEW),
    };
    let colours = raster.approximate.then_some(APPROXIMATE);
    let all: Vec<&str> = [part, colours, note].into_iter().flatten().collect();
    (!all.is_empty()).then(|| all.join(" — "))
}

// The error when the shared frame (a memfd) cannot be mapped into this process.
const NO_FRAME: &str = "the frame could not be mapped";

/// Draws `raster` into `frame` over its backdrop: the underlay is only resolved (an image only
/// read) when something shows through. Gives the phase times (resample, colour, write) and the
/// underlay's note.
fn finish(
    raster: &Raster,
    icc: Option<&[u8]>,
    orientation: Orientation,
    params: &JobParams,
    under: &mut Option<(Underlay, Option<String>)>,
    frame: &mut FrameMemory,
) -> (Result<[u32; 3], String>, Option<String>) {
    let (underlay_now, note) = if raster.channels == Channels::Rgba {
        let (u, why) = under.get_or_insert_with(|| underlay(&params.transparency));
        (u.clone(), why.clone())
    } else {
        (Underlay::Checker, None)
    };
    let backdrop = Backdrop { margin: params.margin, underlay: underlay_now };
    let drawn = draw(raster, icc, orientation, params, &backdrop, frame.bytes_mut())
        .map(|rendered| rendered.micros)
        .map_err(|e| e.to_string());
    (drawn, note)
}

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

/// The image as a PNG for the clipboard (docs/plan.md §4.8): full resolution, the file's
/// orientation and the view's flips and turns applied, so what is pasted looks like what is
/// shown. For an animation, `frame` is the frame showing (composed in full); without one, its
/// still image.
pub(crate) fn encode_png(
    loaded: &mut Loaded,
    view: Orientation,
    frame: Option<u32>,
) -> Result<Vec<u8>, String> {
    let Loaded::Image { format, data, info, cache, animated, .. } = loaded else {
        return Err("nothing to copy".into());
    };
    let full = match (frame, animated.as_deref_mut()) {
        (Some(n), Some(anim)) => anim.frame(n).map_err(|e| e.to_string())?.3.raster.clone(),
        _ => match cache.as_deref().map(Pyramid::base).filter(|r| r.size == info.stored) {
            Some(raster) => raster.clone(),
            None => contain(|| format.decode(data, info, info.stored, Limits::default()))
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?,
        },
    };
    let shown = cartouche_pipeline::orient(&full, info.orientation.then(view))
        .ok_or("the image could not be turned")?;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, shown.size.width(), shown.size.height());
    encoder.set_color(match shown.channels {
        Channels::Rgb => png::ColorType::Rgb,
        Channels::Rgba => png::ColorType::Rgba,
    });
    encoder.set_depth(png::BitDepth::Eight);
    // Fast: a paste waits for it, and the clipboard is not an archive.
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&shown.pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// Renders the frame for `params` into the frame `slot` gives.
pub(crate) fn render(loaded: &mut Loaded, params: &JobParams, slot: &mut dyn FrameSlot) -> Outcome {
    let failed_load = matches!(loaded, Loaded::Failed);
    still_if_it_cannot_play(loaded, params.frame);
    let mut note = None;
    let mut micros = [0u32; 4];
    let mut soft = false;
    let mut frame_info = None;
    let rendered = contain(|| match loaded {
        Loaded::Pattern => {
            let frame = slot.frame().ok_or(NO_FRAME)?;
            let start = std::time::Instant::now();
            let drawn =
                render_pattern(params.plan, params.layout, params.margin, frame.bytes_mut());
            micros[3] = u32::try_from(start.elapsed().as_micros()).unwrap_or(u32::MAX);
            drawn.map_err(|e| e.to_string())
        }
        Loaded::Image { info, under, animated: Some(anim), .. } if params.frame.is_some() => {
            // An animation frame: composed by the format, drawn as it is (frames change too
            // often to keep a pyramid of each).
            let orientation = info.orientation.then(params.view);
            let (index, count, passes, composed) =
                anim.frame(params.frame.unwrap_or(0)).map_err(|e| e.to_string())?;
            frame_info = Some(FrameInfo { index, delay_ms: composed.delay_ms, count, passes });
            let icc = info.icc.as_deref();
            let target = slot.frame().ok_or(NO_FRAME)?;
            let (drawn, why) = finish(&composed.raster, icc, orientation, params, under, target);
            note = notes(&composed.raster, why.as_deref());
            micros[1..].copy_from_slice(&drawn?);
            Ok(())
        }
        Loaded::Image { format, data, info, cache, under, .. } => {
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
            let icc = info.icc.as_deref();
            let target = slot.frame().ok_or(NO_FRAME)?;
            let (drawn, why) = finish(raster, icc, orientation, params, under, target);
            note = notes(pyramid.base(), why.as_deref());
            let drawn = drawn.map(|m| micros[1..].copy_from_slice(&m));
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
    Outcome { failed, note, micros, soft, frame: frame_info }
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
        let super::Probed::Image { shown, .. } = probed else { panic!("the SVG probes") };
        let params = JobParams {
            plan: Plan { window: shown, image: shown },
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Checker,
            view: Orientation::Identity,
            fast: false,
            viewport: None,
            tiled: false,
            frame: None,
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
            frame: None,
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
    fn animation_frames_are_drawn_by_index_and_wrap_once_the_count_is_known() {
        use super::{FrameInfo, JobParams, Probed, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::PixelLayout;
        use cartouche_pipeline::Plan;
        let gif = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/anim/disposal.gif");
        let (mut loaded, probed) = load(&Source::File(gif));
        let Probed::Image { shown, animated: true, .. } = probed else { panic!("an animation") };
        let (mut frame, _fd) =
            FrameMemory::new(usize::try_from(shown.pixels() * 4).unwrap()).unwrap();
        let mut draw = |n: u32| {
            let params = JobParams {
                plan: Plan { window: shown, image: shown },
                layout: PixelLayout::Bgrx,
                margin: [0, 0, 0],
                transparency: Transparency::Checker,
                view: Orientation::Identity,
                fast: false,
                viewport: None,
                tiled: false,
                frame: Some(n),
            };
            let outcome = render(&mut loaded, &params, &mut frame);
            assert_eq!(outcome.failed, None);
            (outcome.frame.unwrap(), frame.bytes_mut().to_vec())
        };
        // The fixture plays twice in all.
        let info = |index, delay_ms, count| FrameInfo { index, delay_ms, count, passes: 2 };
        let (f0, first) = draw(0);
        assert_eq!(f0, info(0, 100, None));
        assert_eq!(draw(1).0, info(1, 20, None));
        assert_eq!(draw(3).0, info(3, 100, None), "forwards, skipping one");
        // Past the end: the pass is counted and the index wraps.
        let (wrapped, pixels) = draw(4);
        assert_eq!(wrapped, info(0, 100, Some(4)));
        assert_eq!(pixels, first, "frame 0 again, composed afresh");
        // Backwards: replayed from the start.
        assert_eq!(draw(2).0, info(2, 100, Some(4)));
        assert_eq!(draw(1).0, info(1, 20, Some(4)));
    }

    #[test]
    fn a_film_whose_first_frame_cannot_be_shown_is_shown_as_the_still() {
        use super::{JobParams, Loaded, Source, load, render};
        use crate::animated::Animated;
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::{Animation, FormatError, Frame, Passes, PixelLayout, Size};
        use cartouche_pipeline::Plan;
        struct Broken;
        impl Animation for Broken {
            fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
                Err(FormatError::Truncated)
            }
            fn restart(&mut self) -> Result<(), FormatError> {
                Ok(())
            }
            fn passes(&self) -> Passes {
                Passes::Forever
            }
        }
        let png =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/png/rgb8.png");
        let size = Size::new(64, 48).unwrap();
        let (mut frame, _fd) = FrameMemory::new(64 * 48 * 4).unwrap();
        let mut draw = |broken: bool, n: Option<u32>| {
            let (mut loaded, _probed) = load(&Source::File(png.clone()));
            let Loaded::Image { animated, .. } = &mut loaded else { panic!("an image") };
            if broken {
                *animated = Some(Box::new(Animated::new(Box::new(Broken), 0)));
            }
            let params = JobParams {
                plan: Plan { window: size, image: size },
                layout: PixelLayout::Bgrx,
                margin: [0, 0, 0],
                transparency: Transparency::Checker,
                view: Orientation::Identity,
                fast: false,
                viewport: None,
                tiled: false,
                frame: n,
            };
            let outcome = render(&mut loaded, &params, &mut frame);
            assert_eq!((outcome.failed, outcome.note, outcome.frame), (None, None, None));
            frame.bytes_mut().to_vec()
        };
        let still = draw(false, None);
        assert_eq!(draw(true, Some(0)), still);
    }

    #[test]
    fn a_film_that_breaks_after_its_first_frame_says_so_and_is_still_a_film() {
        use super::{JobParams, Loaded, Source, load, render};
        use crate::animated::Animated;
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::{
            Animation, Channels, FormatError, Frame, Passes, PixelLayout, Raster, Size,
        };
        use cartouche_pipeline::Plan;
        struct Breaks(Option<Frame>);
        impl Animation for Breaks {
            fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
                self.0.take().map(Some).ok_or(FormatError::Truncated)
            }
            fn restart(&mut self) -> Result<(), FormatError> {
                Ok(())
            }
            fn passes(&self) -> Passes {
                Passes::Forever
            }
        }
        let png =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures/png/rgb8.png");
        let size = Size::new(64, 48).unwrap();
        let raster = Raster::new(size, Channels::Rgb, vec![9; 64 * 48 * 3]).unwrap();
        let film = Breaks(Some(Frame { raster, delay_ms: 40 }));
        let (mut loaded, _probed) = load(&Source::File(png));
        let Loaded::Image { animated, .. } = &mut loaded else { panic!("an image") };
        *animated = Some(Box::new(Animated::new(Box::new(film), 0)));
        let (mut frame, _fd) = FrameMemory::new(64 * 48 * 4).unwrap();
        let mut draw = |n: u32| {
            let params = JobParams {
                plan: Plan { window: size, image: size },
                layout: PixelLayout::Bgrx,
                margin: [0, 0, 0],
                transparency: Transparency::Checker,
                view: Orientation::Identity,
                fast: false,
                viewport: None,
                tiled: false,
                frame: Some(n),
            };
            let outcome = render(&mut loaded, &params, &mut frame);
            (outcome.failed.is_some(), outcome.frame.map(|own| own.index))
        };
        assert_eq!(draw(0), (false, Some(0)));
        assert_eq!(draw(1), (true, None), "the second frame, which cannot be read");
        assert_eq!(draw(0), (false, Some(0)), "the first is there still");
    }

    #[test]
    fn a_render_without_a_frame_shows_the_still_not_the_animation() {
        use super::{JobParams, Probed, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::PixelLayout;
        use cartouche_pipeline::Plan;
        // An APNG whose default image (yellow) is not part of its animation.
        let apng = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../formats/tests/fixtures/anim/default-image.apng");
        let (mut loaded, probed) = load(&Source::File(apng));
        let Probed::Image { shown, animated: true, .. } = probed else { panic!("an animation") };
        let (mut frame, _fd) =
            FrameMemory::new(usize::try_from(shown.pixels() * 4).unwrap()).unwrap();
        let mut corner = |n: Option<u32>| {
            let params = JobParams {
                plan: Plan { window: shown, image: shown },
                layout: PixelLayout::Bgrx,
                margin: [0, 0, 0],
                transparency: Transparency::Checker,
                view: Orientation::Identity,
                fast: false,
                viewport: None,
                tiled: false,
                frame: n,
            };
            let outcome = render(&mut loaded, &params, &mut frame);
            assert_eq!(outcome.failed, None);
            assert_eq!(outcome.frame.is_some(), n.is_some());
            let px = frame.bytes_mut()[..4].to_vec();
            [px[2], px[1], px[0]]
        };
        assert_eq!(corner(None), [255, 255, 0], "the still: the default image");
        assert_ne!(corner(Some(0)), [255, 255, 0], "frame 0 of the animation");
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
            frame: None,
        };
        let frame_for = |size: Size| FrameMemory::new(usize::try_from(size.pixels() * 4).unwrap());
        // The reference: the whole image at its own size, from a fresh load.
        let (mut fresh, probed) = load(&Source::File(jpeg.clone()));
        let super::Probed::Image { shown: full, .. } = probed else { panic!("the fixture probes") };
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
        let super::Probed::Image { shown, .. } = probed else { panic!("the fixture probes") };
        let params = JobParams {
            plan: Plan { window: shown, image: shown },
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Image("/nonexistent/tile.png".into()),
            view: Orientation::Identity,
            fast: false,
            viewport: None,
            tiled: false,
            frame: None,
        };
        let (mut frame, _fd) =
            FrameMemory::new(usize::try_from(shown.pixels() * 4).unwrap()).unwrap();
        let outcome = render(&mut loaded, &params, &mut frame);
        assert_eq!(outcome, super::Outcome { micros: outcome.micros, ..super::Outcome::default() });
    }

    #[test]
    fn a_damaged_file_is_shown_in_part_and_the_title_says_so() {
        use super::{JobParams, Source, load, render};
        use crate::config::Transparency;
        use cartouche_display::FrameMemory;
        use cartouche_format::{Channels, Extent, PixelLayout, Raster, Size};
        use cartouche_pipeline::Plan;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures");
        // A still, and a GIF (which is drawn as an animation of one frame).
        let damaged = "damaged, shown in part";
        for (name, sound, cut_short) in [
            ("png/rgb8.png", None, damaged),
            ("jpeg/baseline-420.jpg", None, damaged),
            ("gif/palette.gif", None, damaged),
            // Inks, without their profile.
            (
                "jpeg/cmyk.jpg",
                Some("approximate colors"),
                "damaged, shown in part — approximate colors",
            ),
        ] {
            let whole = std::fs::read(fixtures.join(name)).unwrap();
            let file = name.replace('/', "-");
            let cut = std::env::temp_dir().join(format!("cartouche-{}-{file}", std::process::id()));
            for (data, note) in
                [(&whole[..], sound), (&whole[..whole.len() * 7 / 8], Some(cut_short))]
            {
                std::fs::write(&cut, data).unwrap();
                let (mut loaded, probed) = load(&Source::File(cut.clone()));
                let super::Probed::Image { shown, animated, .. } = probed else { panic!("{name}") };
                let params = JobParams {
                    plan: Plan { window: shown, image: shown },
                    layout: PixelLayout::Bgrx,
                    margin: [0, 0, 0],
                    transparency: Transparency::Checker,
                    view: Orientation::Identity,
                    fast: false,
                    viewport: None,
                    tiled: false,
                    frame: animated.then_some(0),
                };
                let (mut frame, _fd) =
                    FrameMemory::new(usize::try_from(shown.pixels() * 4).unwrap()).unwrap();
                // Twice: the second is drawn from the raster kept from the first.
                for _ in 0..2 {
                    let outcome = render(&mut loaded, &params, &mut frame);
                    assert_eq!(outcome.failed, None, "{name}");
                    assert_eq!(outcome.note.as_deref(), note, "{name}");
                }
            }
            std::fs::remove_file(&cut).unwrap();
        }
        let size = Size::new(1, 1).unwrap();
        let said = |extent, approximate, note: Option<&str>| {
            let raster = Raster::new(size, Channels::Rgb, vec![0; 3]).unwrap();
            let raster = Raster { extent, approximate, ..raster };
            super::notes(&raster, note)
        };
        let both = said(Extent::Damaged, false, Some("no such file"));
        assert_eq!(both.as_deref(), Some("damaged, shown in part — no such file"));
        // A drawing with something left out may be sound: it is not called damaged.
        assert_eq!(said(Extent::LeftOut, false, None).as_deref(), Some("shown in part"));
        assert_eq!(said(Extent::Preview, false, None).as_deref(), Some("preview"));
        assert_eq!(said(Extent::Whole, false, None), None);
        let all = said(Extent::Damaged, true, Some("no such file"));
        let wanted = "damaged, shown in part — approximate colors — no such file";
        assert_eq!(all.as_deref(), Some(wanted));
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
            frame: None,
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
