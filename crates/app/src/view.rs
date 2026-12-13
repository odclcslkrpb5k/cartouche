//! One window, from connection to close (docs/plan.md §4.1): the startup path the gate's display
//! tests watch.
//!
//! A worker reads and probes the file while the main thread connects to X; once the window's size
//! is planned, the worker decodes at the scaled size and renders into the shared frame, and hands
//! the frame back by value before it is presented (§4.2), so the server never reads memory still
//! being written. A decoder panic is caught at the worker boundary (ER-5).

use crate::config::{Config, ConfigError, Transparency};
use crate::title;
use cartouche_display::{Display, DisplayError, FrameMemory, UiEvent};
use cartouche_format::{Channels, Format, ImageInfo, Limits, PixelLayout, Size};
use cartouche_pipeline::{
    Backdrop, Plan, Underlay, contain, plan, render_background, render_image, render_pattern,
    stored_target,
};
use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;

/// The window size when there is no image to size it by (docs/plan.md §4.6).
const ERROR_WINDOW: (u32, u32) = (640, 480);

#[derive(Debug)]
pub(crate) enum ViewError {
    Display(DisplayError),
    NoRoom,
    /// The worker vanished (it panicked outside the contained decode).
    Worker,
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Display(e) => e.fmt(f),
            Self::NoRoom => f.write_str("the window manager's decorations leave no room"),
            Self::Worker => f.write_str("the decoding thread failed"),
        }
    }
}

impl From<DisplayError> for ViewError {
    fn from(e: DisplayError) -> Self {
        Self::Display(e)
    }
}

/// What to show.
#[derive(Debug)]
pub(crate) enum Source {
    File(PathBuf),
    /// A generated test image (the gate's display tests, docs/plan.md §6).
    Pattern(Size),
}

/// The worker's first answer: what the window must hold.
enum Probed {
    /// The image's size as shown, and its own size for the title.
    Image {
        shown: Size,
    },
    Failed(String),
}

/// The worker's second answer: the finished frame, and the error that replaced the image if any.
struct Done {
    frame: FrameMemory,
    failed: Option<String>,
    /// Something the title should mention though the image showed (an unusable underlay).
    note: Option<String>,
}

struct Job {
    plan: Plan,
    layout: PixelLayout,
    margin: [u8; 3],
    transparency: Transparency,
    frame: FrameMemory,
}

/// The largest underlay image Cartouche tiles (it is decoded whole, at its own size).
const UNDERLAY_LIMITS: Limits = Limits { max_side: 4096, max_pixels: 16_000_000 };

/// The underlay for a raster with alpha, loading an image underlay if one is configured; an
/// image that cannot be used falls back to the checker, with a note for the title.
fn underlay(transparency: &Transparency) -> (Underlay, Option<String>) {
    match transparency {
        Transparency::Checker => (Underlay::Checker, None),
        Transparency::Colour(c) => (Underlay::Colour(*c), None),
        Transparency::Image(path) => {
            let loaded = std::fs::read(path).map_err(|e| io_reason(&e)).and_then(|data| {
                let format =
                    cartouche_formats::sniff(&data).ok_or_else(|| "not an image".to_owned())?;
                let info = format.probe(&data, UNDERLAY_LIMITS).map_err(|e| e.to_string())?;
                format.decode(&data, &info, info.stored, UNDERLAY_LIMITS).map_err(|e| e.to_string())
            });
            match loaded {
                Ok(raster) => (Underlay::Image(raster), None),
                Err(reason) => (Underlay::Checker, Some(format!("transparency image: {reason}"))),
            }
        }
    }
}

/// Everything the worker holds between probe and render.
enum Loaded {
    Image { format: &'static dyn Format, data: Vec<u8>, info: ImageInfo },
    Pattern,
    Failed,
}

fn load(source: &Source) -> (Loaded, Probed) {
    match source {
        Source::Pattern(size) => (Loaded::Pattern, Probed::Image { shown: *size }),
        Source::File(path) => {
            let data = match std::fs::read(path) {
                Ok(d) => d,
                Err(e) => return (Loaded::Failed, Probed::Failed(io_reason(&e))),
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

/// A kind, never the path the system quoted (DP-3).
fn io_reason(e: &std::io::Error) -> String {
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

/// Renders the job's frame: the failure that replaced the image, and a note for the title.
fn render(loaded: &Loaded, job: &mut Job) -> (Option<String>, Option<String>) {
    let mut note = None;
    let rendered = contain(|| match loaded {
        Loaded::Pattern => render_pattern(job.plan, job.layout, job.margin, job.frame.bytes_mut())
            .map_err(|e| e.to_string()),
        Loaded::Image { format, data, info } => {
            let hint = stored_target(job.plan.image, info.orientation);
            let raster =
                format.decode(data, info, hint, Limits::default()).map_err(|e| e.to_string())?;
            // The underlay is only resolved (an image only read) when something shows through.
            let under = if raster.channels == Channels::Rgba {
                let (under, why) = underlay(&job.transparency);
                note = why;
                under
            } else {
                Underlay::Checker
            };
            let backdrop = Backdrop { margin: job.margin, underlay: under };
            render_image(
                &raster,
                info.icc.as_deref(),
                info.orientation,
                job.plan,
                job.layout,
                &backdrop,
                job.frame.bytes_mut(),
            )
            .map(|_rendered| ())
            .map_err(|e| e.to_string())
        }
        Loaded::Failed => Ok(()),
    });
    let failed = match rendered {
        Ok(Ok(())) => None,
        Ok(Err(reason)) => Some(reason),
        Err(panicked) => Some(panicked.to_string()),
    };
    if failed.is_some() || matches!(loaded, Loaded::Failed) {
        render_background(job.layout, job.margin, job.frame.bytes_mut());
    }
    (failed, note)
}

/// The microseconds since `CARTOUCHE_TIMELINE_T0` (a `CLOCK_MONOTONIC` time in ns, set by the
/// benchmark that launched us), or `None` when it is not set.
struct Timeline {
    t0_ns: Option<u128>,
    start: Instant,
    marks: Vec<(&'static str, u128)>,
    /// The planned window and image, so a test can render its own reference at that size.
    plan: Option<Plan>,
}

impl Timeline {
    fn new() -> Self {
        let t0_ns = std::env::var("CARTOUCHE_TIMELINE_T0").ok().and_then(|v| v.parse().ok());
        Self { t0_ns, start: Instant::now(), marks: Vec::new(), plan: None }
    }

    fn mark(&mut self, what: &'static str) {
        if self.t0_ns.is_some() {
            self.marks.push((what, self.start.elapsed().as_micros()));
        }
    }

    /// One line, `timeline main_us=.. k=us ..`: `main_us` is when main started after t0.
    fn line(&self) -> Option<String> {
        let t0 = self.t0_ns?;
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now_ns = u128::try_from(now.tv_sec)
            .ok()?
            .checked_mul(1_000_000_000)?
            .checked_add(u128::try_from(now.tv_nsec).ok()?)?;
        let since_start = self.start.elapsed().as_nanos();
        let main_us = now_ns.checked_sub(since_start)?.checked_sub(t0)? / 1000;
        let rest: Vec<String> =
            self.marks.iter().map(|(k, v)| format!("{k}={}", main_us.saturating_add(*v))).collect();
        let sizes = self.plan.map_or_else(String::new, |p| {
            format!(
                " window={}x{} image={}x{}",
                p.window.width(),
                p.window.height(),
                p.image.width(),
                p.image.height()
            )
        });
        Some(format!("timeline main={main_us} {}{sizes}", rest.join(" ")))
    }
}

/// Shows `source` until the user closes the window.
pub(crate) fn show(
    source: Source,
    config: Config,
    config_error: Option<ConfigError>,
) -> Result<(), ViewError> {
    let mut timeline = Timeline::new();
    let name = match &source {
        Source::File(p) => title::display_name(p.file_name().unwrap_or(p.as_os_str())),
        Source::Pattern(s) => format!("pattern {}×{}", s.width(), s.height()),
    };
    let (probed_tx, probed_rx) = mpsc::channel::<Probed>();
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let (done_tx, done_rx) = mpsc::channel::<Done>();
    let worker = std::thread::spawn(move || {
        let (loaded, probed) = load(&source);
        if probed_tx.send(probed).is_err() {
            return;
        }
        if let Ok(mut job) = job_rx.recv() {
            let (failed, note) = render(&loaded, &mut job);
            // A failed send means the main thread is gone, and nothing is left to tell.
            if done_tx.send(Done { frame: job.frame, failed, note }).is_err() {}
        }
    });

    let mut display = Display::connect()?;
    timeline.mark("conn");
    let probed = probed_rx.recv().map_err(|_e| ViewError::Worker)?;
    timeline.mark("probed");
    let pending = display.prepare(&name)?;
    let area = display.client_area(&pending).ok_or(ViewError::NoRoom)?;
    let (planned, mut caption, probe_failed) = match probed {
        Probed::Image { shown } => {
            let p = plan(shown, area, config.min);
            (p, title::for_image(&name, shown, p.image), false)
        }
        Probed::Failed(reason) => {
            let error_size = Size::new(ERROR_WINDOW.0, ERROR_WINDOW.1).ok_or(ViewError::NoRoom)?;
            (plan(error_size, area, config.min), title::for_error(&name, &reason), true)
        }
    };
    if let Some(e) = config_error {
        caption = format!("{caption} — config error: line {}", e.line);
    }
    display.rename_pending(&pending, &caption)?;
    let (mut shown, frame) = display.show(pending, planned.window)?;
    timeline.mark("map");
    timeline.plan = Some(planned);
    job_tx
        .send(Job {
            plan: planned,
            layout: display.layout(),
            margin: config.background,
            transparency: config.transparency,
            frame,
        })
        .map_err(|_e| ViewError::Worker)?;
    let done = done_rx.recv().map_err(|_e| ViewError::Worker)?;
    timeline.mark("rendered");
    if worker.join().is_err() {
        return Err(ViewError::Worker);
    }
    display.present_first(&mut shown, done.frame)?;
    timeline.mark("presented");
    // A decode that failed after the window was planned: the frame is the background, and the
    // title says why.
    if let Some(reason) = done.failed.filter(|_| !probe_failed) {
        display.retitle(&shown, &title::for_error(&name, &reason))?;
    } else if let Some(note) = done.note {
        display.retitle(&shown, &format!("{caption} — {note}"))?;
    }
    if let Some(line) = timeline.line() {
        // Measurement output; nothing to do if stdout is gone.
        if crate::output::out(&line).is_err() {}
    }
    // Close is the only request until M4 adds the view keys.
    let UiEvent::Close = display.next_event(&shown)?;
    Ok(())
}
