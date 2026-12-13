//! One window, from connection to close (docs/plan.md §4.1): the startup path the gate's display
//! tests watch.
//!
//! The decode helper process (§7) reads and probes the file while the main thread connects to X;
//! once the window's size is planned, it decodes at the scaled size and renders into the shared
//! frame, and answers before the frame is presented (§4.2), so the server never reads memory still
//! being written. A helper that dies, hangs or answers garbage fails the image, not the viewer.

use crate::config::{Config, ConfigError};
use crate::decode::{JobParams, Outcome, Probed, Source, load, render};
use crate::helper::Helper;
use crate::title;
use cartouche_display::{Display, DisplayError, FrameMemory, UiEvent};
use cartouche_format::Size;
use cartouche_pipeline::{Plan, plan, render_background};
use std::fmt;
use std::sync::mpsc;
use std::time::Instant;

/// The window size when there is no image to size it by (docs/plan.md §4.6).
const ERROR_WINDOW: (u32, u32) = (640, 480);

#[derive(Debug)]
pub(crate) enum ViewError {
    Display(DisplayError),
    NoRoom,
    /// The worker thread vanished (it panicked outside the contained decode).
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

/// Where decoding happens: the helper process (docs/plan.md §7), or a worker thread when the
/// helper cannot be started.
enum Decoder {
    Helper(Helper),
    Thread { probed: mpsc::Receiver<Probed>, job: mpsc::Sender<Job>, done: mpsc::Receiver<Done> },
}

/// A frame to render, sent to the worker thread.
struct Job {
    params: JobParams,
    frame: FrameMemory,
}

/// The worker thread's answer: the frame back, and how rendering went.
struct Done {
    frame: FrameMemory,
    outcome: Outcome,
}

impl Decoder {
    fn spawn(source: Source) -> Self {
        if let Ok(helper) = Helper::spawn(&source) {
            return Self::Helper(helper);
        }
        let (probed_tx, probed) = mpsc::channel::<Probed>();
        let (job, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done) = mpsc::channel::<Done>();
        // Detached on purpose: it ends with its channels, and a hang in it is the thread path's
        // known limit (the helper process exists for that).
        drop(std::thread::spawn(move || {
            let (loaded, answer) = load(&source);
            if probed_tx.send(answer).is_err() {
                return;
            }
            if let Ok(mut job) = job_rx.recv() {
                let outcome = render(&loaded, &job.params, &mut job.frame);
                // A failed send means the main thread is gone, and nothing is left to tell.
                if done_tx.send(Done { frame: job.frame, outcome }).is_err() {}
            }
        }));
        Self::Thread { probed, job, done }
    }

    /// What the window must hold; a decoder that failed is a probe that failed.
    fn probed(&mut self) -> Probed {
        match self {
            Self::Helper(h) => h.probed().unwrap_or_else(|f| Probed::Failed(f.reason().into())),
            Self::Thread { probed, .. } => probed
                .recv()
                .unwrap_or_else(|_e| Probed::Failed("the decoding thread failed".into())),
        }
    }

    /// Renders into `frame` and gives it back. Whatever went wrong, the frame returned is safe to
    /// present: nothing writes to it any more, and on failure it is the background.
    fn render(
        self,
        params: JobParams,
        mut frame: FrameMemory,
    ) -> Result<(FrameMemory, Outcome), ViewError> {
        let (layout, margin) = (params.layout, params.margin);
        let outcome = match self {
            Self::Helper(h) => h
                .render(&params, &frame)
                .unwrap_or_else(|f| Outcome { failed: Some(f.reason().into()), note: None }),
            Self::Thread { job, done, .. } => {
                job.send(Job { params, frame }).map_err(|_e| ViewError::Worker)?;
                let d = done.recv().map_err(|_e| ViewError::Worker)?;
                frame = d.frame;
                d.outcome
            }
        };
        if outcome.failed.is_some() {
            render_background(layout, margin, frame.bytes_mut());
        }
        Ok((frame, outcome))
    }
}

/// The microseconds since `CARTOUCHE_TIMELINE_T0` (a `CLOCK_MONOTONIC` time in ns, set by the
/// benchmark that launched us), or `None` when it is not set.
struct Timeline {
    t0_ns: Option<u128>,
    start: Instant,
    marks: Vec<(&'static str, u128)>,
    /// The planned window and image, so a test can render its own reference at that size.
    plan: Option<Plan>,
    /// Which decoder ran: "helper" or "thread" (the gate requires the helper).
    decoder: &'static str,
}

impl Timeline {
    fn new() -> Self {
        let t0_ns = std::env::var("CARTOUCHE_TIMELINE_T0").ok().and_then(|v| v.parse().ok());
        Self { t0_ns, start: Instant::now(), marks: Vec::new(), plan: None, decoder: "" }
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
        Some(format!("timeline main={main_us} {}{sizes} decoder={}", rest.join(" "), self.decoder))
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
    let mut decoder = Decoder::spawn(source);
    timeline.mark("spawned");
    timeline.decoder = match decoder {
        Decoder::Helper(_) => "helper",
        Decoder::Thread { .. } => "thread",
    };

    let mut display = Display::connect()?;
    timeline.mark("conn");
    let probed = decoder.probed();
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
    let params = JobParams {
        plan: planned,
        layout: display.layout(),
        margin: config.background,
        transparency: config.transparency,
    };
    let (frame, outcome) = decoder.render(params, frame)?;
    timeline.mark("rendered");
    display.present_first(&mut shown, frame)?;
    timeline.mark("presented");
    // A decode that failed after the window was planned: the frame is the background, and the
    // title says why.
    if let Some(reason) = outcome.failed.filter(|_| !probe_failed) {
        display.retitle(&shown, &title::for_error(&name, &reason))?;
    } else if let Some(note) = outcome.note {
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
