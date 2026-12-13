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
use cartouche_pipeline::{Plan, plan};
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
    Thread {
        probed: mpsc::Receiver<Probed>,
        job: mpsc::Sender<Job>,
        done: mpsc::Receiver<Done>,
    },
    /// The probe failed: nothing will be decoded, and no helper ever sees the frame (M2
    /// review: a helper that had failed its probe was still sent the frame).
    Failed,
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
        let answer = match self {
            Self::Helper(h) => h.probed().unwrap_or_else(|f| Probed::Failed(f.reason().into())),
            Self::Thread { probed, .. } => probed
                .recv()
                .unwrap_or_else(|_e| Probed::Failed("the decoding thread failed".into())),
            Self::Failed => Probed::Failed("nothing to decode".into()),
        };
        if matches!(answer, Probed::Failed(_)) {
            // Dropping a helper kills and reaps it; a thread ends with its channels.
            *self = Self::Failed;
        }
        answer
    }

    /// Renders into `frame` and gives it back. Whatever went wrong, the frame returned is safe to
    /// present: nothing writes to it any more, and on failure it is the background. A helper that
    /// rendered successfully comes back too, to be reaped after the present.
    fn render(
        self,
        params: JobParams,
        mut frame: FrameMemory,
    ) -> Result<(FrameMemory, Outcome, Option<Helper>), ViewError> {
        let (layout, margin, window) = (params.layout, params.margin, params.plan.window);
        let mut finished = None;
        let outcome = match self {
            Self::Helper(h) => match h.render(&params, &frame) {
                Ok((outcome, helper)) => {
                    // A helper that reports failure is reaped before its frame is overwritten.
                    if outcome.failed.is_none() {
                        finished = Some(helper);
                    }
                    outcome
                }
                Err(f) => Outcome { failed: Some(f.reason().into()), ..Outcome::default() },
            },
            Self::Thread { job, done, .. } => {
                job.send(Job { params, frame }).map_err(|_e| ViewError::Worker)?;
                let d = done.recv().map_err(|_e| ViewError::Worker)?;
                frame = d.frame;
                d.outcome
            }
            // The probe's failure is already the title; the frame is only the background.
            Self::Failed => {
                crate::logo::render(layout, margin, window, frame.bytes_mut());
                Outcome::default()
            }
        };
        if outcome.failed.is_some() {
            crate::logo::render(layout, margin, window, frame.bytes_mut());
        }
        Ok((frame, outcome, finished))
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
    /// Where the decoration sizes came from: "wm", "estimated" (a timeout) or "none".
    extents: &'static str,
    /// The renderer's own phase times in µs: decode, resample, colour, write.
    phases: [u32; 4],
}

impl Timeline {
    fn new() -> Self {
        let t0_ns = std::env::var("CARTOUCHE_TIMELINE_T0").ok().and_then(|v| v.parse().ok());
        Self {
            t0_ns,
            start: Instant::now(),
            marks: Vec::new(),
            plan: None,
            decoder: "",
            extents: "",
            phases: [0; 4],
        }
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
        Some(format!(
            "timeline main={main_us} {}{sizes} decoder={} extents={} decode_us={} resample_us={} \
             colour_us={} write_us={}",
            rest.join(" "),
            self.decoder,
            self.extents,
            self.phases[0],
            self.phases[1],
            self.phases[2],
            self.phases[3]
        ))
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
        Decoder::Failed => "none",
    };

    let mut display = Display::connect()?;
    timeline.mark("conn");
    // The window is prepared while the helper probes: neither needs the other (M2 review).
    let pending = display.prepare(&name)?;
    timeline.extents = pending.extents_source().as_str();
    let probed = decoder.probed();
    timeline.mark("probed");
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
        caption = format!("{caption} — config error: {e}");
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
    let (frame, outcome, finished) = decoder.render(params, frame)?;
    timeline.mark("rendered");
    timeline.phases = outcome.micros;
    // The title is final before the frame is shown, so the window never shows a picture under a
    // title that is about to change (M2 review; the RECORD oracle refuses a title change after
    // the present). A decode that failed after planning: the frame is the background, and the
    // title says why.
    if let Some(final_caption) = final_title(&name, &caption, probe_failed, outcome) {
        display.retitle(&shown, &final_caption)?;
    }
    display.present_first(&mut shown, frame)?;
    timeline.mark("presented");
    // It said it was done and exits by itself; reaped now, off the critical path.
    drop(finished);
    if let Some(line) = timeline.line() {
        // Measurement output; nothing to do if stdout is gone.
        if crate::output::out(&line).is_err() {}
    }
    // Close is the only request until M4 adds the view keys.
    let UiEvent::Close = display.next_event(&shown)?;
    Ok(())
}

/// The title once rendering is over, if it differs from the planned `caption`.
fn final_title(name: &str, caption: &str, probe_failed: bool, outcome: Outcome) -> Option<String> {
    if let Some(reason) = outcome.failed.filter(|_| !probe_failed) {
        return Some(title::for_error(name, &reason));
    }
    outcome.note.map(|note| format!("{caption} — {note}"))
}

#[cfg(test)]
mod tests {
    use super::Decoder;
    use crate::config::Transparency;
    use crate::decode::{JobParams, Probed};
    use crate::helper::Helper;
    use cartouche_display::FrameMemory;
    use cartouche_format::{PixelLayout, Size};
    use cartouche_pipeline::Plan;
    use std::process::Command;

    fn stand_in(script: &str) -> Decoder {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(script);
        Decoder::Helper(Helper::start(cmd).unwrap())
    }

    /// A 64x48 frame full of garbage, as a helper that died mid-render could leave it.
    fn garbage_frame() -> FrameMemory {
        let (mut frame, _fd) = FrameMemory::new(64 * 48 * 4).unwrap();
        frame.bytes_mut().fill(0xab);
        frame
    }

    fn params() -> JobParams {
        let s = Size::new(64, 48).unwrap();
        JobParams {
            plan: Plan { window: s, image: s },
            layout: PixelLayout::Bgrx,
            margin: [1, 2, 3],
            transparency: Transparency::Checker,
        }
    }

    fn is_background(frame: &mut FrameMemory) -> bool {
        frame.bytes_mut().as_chunks::<4>().0.iter().all(|px| *px == [3, 2, 1, 0xff])
    }

    #[test]
    fn a_failed_probe_never_reaches_the_helper_and_the_frame_is_the_background() {
        // A garbled probe answer; the stand-in would then wait for the frame for 30 s.
        let mut d = stand_in("printf '\\001\\000\\000\\000\\377' >&0; exec sleep 30");
        assert!(matches!(d.probed(), Probed::Failed(_)));
        assert!(matches!(d, Decoder::Failed), "the helper is gone after a failed probe");
        let started = std::time::Instant::now();
        let (mut frame, outcome, finished) = d.render(params(), garbage_frame()).unwrap();
        assert!(finished.is_none(), "no helper outlives a failure");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(outcome.failed.is_none(), "the probe's failure is already the title");
        assert!(is_background(&mut frame));
    }

    #[test]
    fn a_helper_that_dies_mid_render_leaves_the_background_not_its_scribbles() {
        // A valid probe answer (64x48), then exit instead of rendering.
        let mut d = stand_in(
            "printf '\\011\\000\\000\\000\\001\\100\\000\\000\\000\\060\\000\\000\\000' >&0; exit 0",
        );
        assert!(matches!(d.probed(), Probed::Image { .. }));
        let (mut frame, outcome, finished) = d.render(params(), garbage_frame()).unwrap();
        assert!(finished.is_none(), "no helper outlives a failure");
        assert_eq!(outcome.failed.as_deref(), Some("the decoder crashed"));
        assert!(is_background(&mut frame));
    }
}
