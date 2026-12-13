//! One window, from connection to close (docs/plan.md §4.1): the startup path the gate's display
//! tests watch. A worker renders into the shared frame and hands it back by value before the
//! frame is presented, so the server never reads memory still being written (§4.2).

use cartouche_display::{Display, DisplayError, FrameMemory, UiEvent};
use cartouche_format::{PixelLayout, Size};
use cartouche_pipeline::{MinSize, Plan, contain, plan, render_pattern};
use std::fmt;
use std::sync::mpsc;

/// The background colour until the configuration file exists (docs/plan.md §4.9): black.
const BACKGROUND: [u8; 3] = [0, 0, 0];

#[derive(Debug)]
pub(crate) enum ViewError {
    Display(DisplayError),
    NoRoom,
    /// The renderer panicked or failed; caught at the worker boundary (ER-5).
    Render,
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Display(e) => e.fmt(f),
            Self::NoRoom => f.write_str("the window manager's decorations leave no room"),
            Self::Render => f.write_str("the frame could not be rendered"),
        }
    }
}

impl From<DisplayError> for ViewError {
    fn from(e: DisplayError) -> Self {
        Self::Display(e)
    }
}

struct Job {
    plan: Plan,
    layout: PixelLayout,
    frame: FrameMemory,
}

/// Shows a generated `image`-sized pattern until the user closes the window.
pub(crate) fn show_pattern(image: Size) -> Result<(), ViewError> {
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let (done_tx, done_rx) = mpsc::channel::<Option<FrameMemory>>();
    let worker = std::thread::spawn(move || {
        if let Ok(mut job) = job_rx.recv() {
            let rendered =
                contain(|| render_pattern(job.plan, job.layout, BACKGROUND, job.frame.bytes_mut()));
            let ok = matches!(rendered, Ok(Ok(())));
            // A failed send means the main thread is gone, and nothing is left to tell.
            if done_tx.send(ok.then_some(job.frame)).is_err() {}
        }
    });

    let mut display = Display::connect()?;
    let pending =
        display.prepare(&format!("cartouche — pattern {}×{}", image.width(), image.height()))?;
    let area = display.client_area(&pending).ok_or(ViewError::NoRoom)?;
    let planned = plan(image, area, MinSize::default());
    let (mut shown, frame) = display.show(pending, planned.window)?;
    job_tx
        .send(Job { plan: planned, layout: display.layout(), frame })
        .map_err(|_e| ViewError::Render)?;
    let frame = done_rx.recv().ok().flatten().ok_or(ViewError::Render)?;
    if worker.join().is_err() {
        return Err(ViewError::Render);
    }
    display.present_first(&mut shown, frame)?;
    // Close is the only request until M4 adds the view keys.
    let UiEvent::Close = display.next_event(&shown)?;
    Ok(())
}
