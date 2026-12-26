//! One window, from connection to close (docs/plan.md §4.1): the startup path the gate's display
//! tests watch.
//!
//! The decode helper process (§7) reads and probes the file while the main thread connects to X;
//! once the window's size is planned, it decodes at the scaled size and renders into the shared
//! frame, and answers before the frame is presented (§4.2), so the server never reads memory still
//! being written. A helper that dies, hangs or answers garbage fails the image, not the viewer.

use crate::config::{Config, ConfigError};
use crate::decode::{FrameInfo, JobParams, Outcome, Probed, Source, load, render};
use crate::folder::{self, Navigation};
use crate::helper::Helper;
use crate::keys::{self, Action};
use crate::title;
use crate::zoom::{self, Zoom};
use cartouche_display::{
    ClipboardRequest, Display, DisplayError, FrameMemory, Kept, UiEvent, Wanted,
};
use cartouche_format::{Orientation, Size};
use cartouche_pipeline::{Plan, fit, plan};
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

mod opening;
mod playback;
mod prefetch;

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
        match Helper::spawn(&source) {
            Ok(helper) => Self::Helper(helper),
            Err(_) => Self::thread(source),
        }
    }

    /// Decodes in a worker thread of this process: the fallback, and a decoder for tests.
    fn thread(source: Source) -> Self {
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
            let mut loaded = loaded;
            // Every render request until the main thread hangs up, as the helper serves them.
            while let Ok(mut job) = job_rx.recv() {
                let outcome = render(&mut loaded, &job.params, &mut job.frame);
                if done_tx.send(Done { frame: job.frame, outcome }).is_err() {
                    return;
                }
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
    /// present: nothing writes to it any more, and on failure it is the error frame. The decoder
    /// stays for later renders (a flip, a rotation, a resize) unless it failed: a helper that
    /// failed is killed and reaped here, before its frame is overwritten, and later renders fail.
    fn render(
        &mut self,
        params: JobParams,
        mut frame: FrameMemory,
    ) -> Result<(FrameMemory, Outcome), ViewError> {
        let (layout, margin, window) = (params.layout, params.margin, params.plan.window);
        let outcome = match std::mem::replace(self, Self::Failed) {
            Self::Helper(h) => match h.render(&params, &frame) {
                Ok((outcome, helper)) => {
                    if outcome.failed.is_none() {
                        *self = Self::Helper(helper);
                    }
                    outcome
                }
                Err(f) => Outcome { failed: Some(f.reason().into()), ..Outcome::default() },
            },
            Self::Thread { probed, job, done } => {
                job.send(Job { params, frame }).map_err(|_e| ViewError::Worker)?;
                let d = done.recv().map_err(|_e| ViewError::Worker)?;
                frame = d.frame;
                *self = Self::Thread { probed, job, done };
                d.outcome
            }
            // The probe's failure is already the title; the frame is only the error frame.
            Self::Failed => {
                crate::logo::render(layout, margin, window, frame.bytes_mut());
                Outcome::default()
            }
        };
        if outcome.failed.is_some() {
            crate::logo::render(layout, margin, window, frame.bytes_mut());
        }
        Ok((frame, outcome))
    }
}

/// With `CARTOUCHE_TIMELINE_T0` set (measurement and the flicker gate), says whether the image
/// just opened was drawn ahead: xtest requires it, so a prefetch that is never used fails.
fn report_navigation(prefetched: bool) {
    report_timeline(&format!("navigated prefetched={prefetched}"));
}

/// The window size turning tiling on asks for (docs/plan.md §4.5): the window doubled within
/// the client area `area`, never smaller than it is; `None` to tile in place, when the window
/// manager owns the size (`managed`: maximized or fullscreen, where it refuses another; owner's
/// test, M7) or doubling gives nothing.
fn tiled_size(window: Size, area: Size, managed: bool) -> Option<Size> {
    if managed {
        return None;
    }
    let grow = |now: u32, room: u32| now.saturating_mul(2).min(room).max(now);
    let doubled =
        Size::new(grow(window.width(), area.width()), grow(window.height(), area.height()))?;
    (doubled != window).then_some(doubled)
}

/// The window manager's close, said on the timeline (what closed a window, when the flicker gate
/// finds it gone).
fn closed_by(what: &str) -> Action {
    report_timeline(&format!("closed by {what}"));
    Action::Close
}

/// What a key asks for; a close is said on the timeline, with the key.
fn key_action(keysym: u32, ctrl: bool) -> Option<Action> {
    match keys::action(keysym, ctrl) {
        Some(Action::Close) => Some(closed_by(&format!("key {keysym:#x} (ctrl {ctrl})"))),
        other => other,
    }
}

/// A line of measurement output, with `CARTOUCHE_TIMELINE_T0` set: what the screen cannot show
/// (a prefetch, the frame cache), so xtest can require it.
fn report_timeline(line: &str) {
    if std::env::var_os("CARTOUCHE_TIMELINE_T0").is_some() {
        // Measurement output; nothing to do if stdout is gone.
        if crate::output::out(line).is_err() {}
    }
}

/// `CARTOUCHE_PROBE_STALL_MS`: how long to stall after asking for a pre-staged change of size,
/// for the flicker gate only (at most 2 s).
fn probe_stall() -> Option<std::time::Duration> {
    let ms: u64 = std::env::var("CARTOUCHE_PROBE_STALL_MS").ok()?.parse().ok()?;
    Some(std::time::Duration::from_millis(ms.min(2000)))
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

/// The title's name for `source` (or `title_name`, given), and its file if it has one.
fn name_and_path(
    source: &Source,
    title_name: Option<String>,
) -> (String, Option<std::path::PathBuf>) {
    let (name, path) = match source {
        Source::File(p) => {
            (title::display_name(p.file_name().unwrap_or(p.as_os_str())), Some(p.clone()))
        }
        Source::Pattern(s) => (format!("pattern {}×{}", s.width(), s.height()), None),
        Source::Nothing | Source::Refused(_) => ("Cartouche".to_owned(), None),
    };
    (title_name.unwrap_or(name), path)
}

/// Shows `source` until the user closes the window.
pub(crate) fn show(
    source: Source,
    files: Vec<std::path::PathBuf>,
    title_name: Option<String>,
    config: Config,
    config_error: Option<ConfigError>,
) -> Result<(), ViewError> {
    let mut timeline = Timeline::new();
    let (name, path) = name_and_path(&source, title_name);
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
    let pending = display.prepare(&name, &crate::logo::window_icon())?;
    timeline.extents = pending.extents_source().as_str();
    let probed = decoder.probed();
    timeline.mark("probed");
    let area = display.client_area(&pending).ok_or(ViewError::NoRoom)?;
    let probed_image = match &probed {
        Probed::Image { shown, .. } => Some(*shown),
        Probed::Failed(_) => None,
    };
    let animated = matches!(probed, Probed::Image { animated: true, .. });
    let (planned, mut caption, probe_failed) = match probed {
        Probed::Image { shown, .. } => {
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
        transparency: config.transparency.clone(),
        view: Orientation::Identity,
        fast: false,
        viewport: None,
        tiled: false,
        // An animation opens on its first frame.
        frame: animated.then_some(0),
    };
    let (frame, outcome) = decoder.render(params, frame)?;
    let note = outcome.note.clone();
    let first_frame = outcome.frame;
    timeline.mark("rendered");
    timeline.phases = outcome.micros;
    // The title is final before the frame is shown, so the window never shows a picture under a
    // title that is about to change (M2 review; the RECORD oracle refuses a title change after
    // the present). A decode that failed after planning: the frame is the background, and the
    // title says why.
    if let Some(final_caption) = final_title(&name, &caption, probe_failed, outcome) {
        display.retitle(&shown, &final_caption)?;
    }
    display.present_first(&mut shown, frame, config.background)?;
    timeline.mark("presented");
    if let Some(line) = timeline.line() {
        // Measurement output; nothing to do if stdout is gone.
        if crate::output::out(&line).is_err() {}
    }
    let image = match probed_image {
        Some(shown_size) if !matches!(decoder, Decoder::Failed) => Some(shown_size),
        _ => None,
    };
    let mut session = Session {
        picture: Picture::new(name, path, image, note, first_frame),
        clip: None,
        pasted: None,
        title_name: None,
        config,
        config_error,
        restore: None,
        area,
        tiled: false,
        untiled: None,
        files,
        nav: None,
        sniffing: None,
        skipped: Skipped::default(),
        prefetch: prefetch::Prefetch::new(prefetch::render_ahead),
        opening: None,
    };
    session.run(&mut display, &mut shown, &mut decoder)
}

/// The picture shown and all that belongs to it alone. Another picture is another value, made whole by
/// [`Picture::new`] and never reset field by field, so nothing of the last one can stay (CD-8).
struct Picture {
    name: String,
    /// The file shown, if any (a copy decodes it again, at full resolution).
    path: Option<std::path::PathBuf>,
    /// The image's size as the file shows it (EXIF applied); `None` for an error window.
    image: Option<Size>,
    /// The underlay's note, if any, kept in the title.
    note: Option<String>,
    /// The view transform from `m`, `v`, `r` and `R`.
    view: Orientation,
    /// The zoom; `None` is fitted to the window.
    zoom: Option<Zoom>,
    /// A drag in progress: where it started, and the zoom then.
    drag: Option<((i32, i32), Zoom)>,
    /// The animation being played, if the image is one.
    playback: Option<playback::Playback>,
    /// The animation's next frame, waiting for its deadline. Dropped before anything else is
    /// staged.
    ahead: Option<Ahead>,
    /// The animation's frames kept on the server, in order from frame 0, with what the helper
    /// said of each (docs/plan.md §4.5: frames cached at display size within a cap). Emptied
    /// whenever the look changes.
    kept: Vec<(Kept, FrameInfo)>,
    /// Whether the frames still fit the cap (all or nothing: one too many empties the cache).
    keeping: bool,
    /// Whether the timeline has said the cache is in use (once a fill).
    kept_said: bool,
}

impl Picture {
    /// A picture as it is first shown: fitted, not turned, an animation at its `first` frame.
    fn new(
        name: String,
        path: Option<std::path::PathBuf>,
        image: Option<Size>,
        note: Option<String>,
        first: Option<FrameInfo>,
    ) -> Self {
        Self {
            name,
            path,
            image,
            note,
            view: Orientation::Identity,
            zoom: None,
            drag: None,
            playback: first.map(|f| playback::Playback::new(f, Instant::now())),
            ahead: None,
            kept: Vec::new(),
            keeping: true,
            kept_said: false,
        }
    }
}

/// The window after its first frame: what the keys change (docs/plan.md §4.5).
struct Session {
    picture: Picture,
    /// What this window has put on the clipboard (docs/plan.md §4.8), while it holds it.
    clip: Option<Clip>,
    /// A pasted image's bytes, held while it shows.
    pasted: Option<crate::paste::Held>,
    /// The name the next opened image takes in the title instead of its file's (`<clipboard>`).
    title_name: Option<String>,
    config: Config,
    config_error: Option<ConfigError>,
    /// While fullscreen, the size to return to.
    restore: Option<Size>,
    /// The client area of the work area: the most a doubled (tiled) window may take.
    area: Size,
    /// Tiled (docs/plan.md §4.5).
    tiled: bool,
    /// While tiled, the size to return to when tiling ends (none if it began fullscreen).
    untiled: Option<Size>,
    /// The files given on the command line (none for a pattern).
    files: Vec<std::path::PathBuf>,
    /// Where Left/Right go: listed at the first key that needs it, after the first frame.
    nav: Option<Navigation>,
    /// The background pass over the navigation set, until its result is taken.
    sniffing: Option<mpsc::Receiver<Navigation>>,
    /// A file passed by because it was deleted since the folder was listed: said once, in the
    /// next title.
    skipped: Skipped,
    /// The neighbours drawn ahead.
    prefetch: prefetch::Prefetch,
    /// An image being opened on a worker (not drawn ahead), until it comes.
    opening: Option<Opening>,
}

/// The most the kept frames of an animation may hold on the server.
const KEEP_BUDGET: usize = 96 << 20;

/// Whether `frames` kept frames of `each` bytes fit [`KEEP_BUDGET`].
fn fits_keep_budget(frames: usize, each: usize) -> bool {
    frames.saturating_mul(each) <= KEEP_BUDGET
}

/// An animation's next frame: drawn and staged, or a kept frame (its index in `kept`).
enum Ahead {
    Drawn(FrameMemory, FrameInfo),
    Kept(usize, FrameInfo),
}

/// What this window has put on the clipboard: the PNG once encoded, or the worker encoding it.
struct Clip {
    png: Option<std::sync::Arc<[u8]>>,
    coming: Option<mpsc::Receiver<Result<Vec<u8>, String>>>,
}

/// The image at `path` as a PNG with `view` applied, through a decode helper of its own (the
/// in-process decoder only if the helper cannot start, as for showing).
fn encode_copy(
    path: std::path::PathBuf,
    view: Orientation,
    frame: Option<u32>,
) -> Result<Vec<u8>, String> {
    let source = Source::File(path);
    if let Ok(mut helper) = Helper::spawn(&source) {
        return match helper.probed() {
            Ok(Probed::Image { .. }) => helper.encode_png(view, frame),
            Ok(Probed::Failed(reason)) => Err(reason),
            Err(failure) => Err(failure.reason().to_owned()),
        };
    }
    let (mut loaded, _probed) = load(&source);
    crate::decode::encode_png(&mut loaded, view, frame)
}

/// An image being opened on a worker: what was asked, since when, whether the title has said
/// so, and the answer to come.
struct Opening {
    request: opening::Request,
    since: Instant,
    said: bool,
    rx: mpsc::Receiver<Option<opening::Opened>>,
}

/// A one-time note for the title.
#[derive(Default)]
struct Skipped(std::cell::Cell<Option<String>>);

impl Skipped {
    fn set(&self, note: String) {
        self.0.set(Some(note));
    }

    fn take_note(&self) -> Option<String> {
        self.0.take()
    }
}

/// What the loop does after an event.
enum Step {
    Close,
    Redraw,
    Nothing,
}

impl Session {
    /// Handles events until the window is closed.
    fn run(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
    ) -> Result<(), ViewError> {
        // A soft frame (drawn from a raster too small during a drag) is redone sharp once the
        // window has been quiet this long (owner, §11).
        const SHARPEN_AFTER: std::time::Duration = std::time::Duration::from_millis(200);
        // While the folder is sniffed in the background, its result is looked for this often
        // when the window is quiet (and at every event).
        const SNIFF_POLL: std::time::Duration = std::time::Duration::from_millis(100);
        self.start_sniff();
        self.prefetch_neighbours(display, shown);
        let mut soft = false;
        let mut last_event = Instant::now();
        loop {
            self.poll_sniff(display, shown)?;
            self.poll_opening(display, shown, decoder)?;
            // An animation's next frame is drawn as soon as the last is shown, and presented at
            // its deadline: every frame whole, on time (docs/plan.md §5).
            if self.picture.ahead.is_none() {
                self.draw_ahead(display, shown, decoder)?;
            }
            let now = Instant::now();
            let due = self
                .picture
                .ahead
                .as_ref()
                .and(self.picture.playback.as_ref())
                .and_then(playback::Playback::next_due);
            let sharpen = soft.then(|| (last_event + SHARPEN_AFTER).saturating_duration_since(now));
            // An image being opened is looked for every 10 ms (its worker cannot wake the loop).
            let poll = match (&self.opening, &self.sniffing) {
                (Some(_), _) => Some(std::time::Duration::from_millis(10)),
                (None, Some(_)) => Some(SNIFF_POLL),
                (None, None) => None,
            };
            let frame_wait = due.map(|d| d.saturating_duration_since(now));
            let wait = [sharpen, poll, frame_wait].into_iter().flatten().min();
            let event = match wait {
                Some(limit) => display.next_event_within(shown, limit)?,
                None => Some(display.next_event(shown)?),
            };
            let Some(event) = event else {
                let now = Instant::now();
                if due.is_some_and(|d| now >= d) {
                    self.present_ahead(display, shown, now)?;
                }
                if soft && now.saturating_duration_since(last_event) >= SHARPEN_AFTER {
                    soft = self.reshow(display, shown, decoder, false)?;
                }
                continue;
            };
            last_event = Instant::now();
            let fast = matches!(event, UiEvent::Resized(_) | UiEvent::Drag { .. });
            match self.handle(display, shown, decoder, event)? {
                Step::Close => {
                    self.hand_over_clipboard(display, shown)?;
                    return Ok(());
                }
                Step::Redraw => soft = self.reshow(display, shown, decoder, fast)?,
                Step::Nothing => {}
            }
        }
    }

    /// Lists and sniffs the navigation set on a thread, after the first frame (plan §4.8), so
    /// the title can show the position once the count is known.
    fn start_sniff(&mut self) {
        if self.files.is_empty() {
            return;
        }
        let files = self.files.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut nav = Navigation::new(&files);
            nav.sniff_all();
            // The viewer may have closed meanwhile: nothing to tell.
            if tx.send(nav).is_err() {}
        });
        self.sniffing = Some(rx);
    }

    /// Takes the background pass's result if it has come, and puts the position in the title.
    fn poll_sniff(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
    ) -> Result<(), ViewError> {
        let Some(rx) = &self.sniffing else { return Ok(()) };
        let pass = match rx.try_recv() {
            Ok(pass) => pass,
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.sniffing = None;
                return Ok(());
            }
        };
        self.sniffing = None;
        match &mut self.nav {
            Some(nav) => nav.adopt(pass),
            None => self.nav = Some(pass),
        }
        if let Some(image) = self.picture.image {
            let drawn = self.job(display.layout(), shown.size(), false).1;
            display.retitle(shown, &self.caption(self.picture.view.display_size(image), drawn))?;
        }
        Ok(())
    }

    /// Draws the animation's next frame and stages it, to be presented at its deadline. When
    /// it wraps past the last pass, playback stops on the frame showing.
    fn draw_ahead(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
    ) -> Result<(), ViewError> {
        let Some(next) = self
            .picture
            .playback
            .as_ref()
            .filter(|p| p.next_due().is_some())
            .map(playback::Playback::next_index)
        else {
            return Ok(());
        };
        self.keep_showing(display, shown)?;
        // Every frame of a pass kept: the next comes from the server, with no render.
        if let Some(count) = self.picture.playback.as_ref().and_then(|p| p.count)
            && self.picture.kept.len() == usize::try_from(count).unwrap_or(usize::MAX)
        {
            let index = next.checked_rem(count).unwrap_or(0);
            let at = usize::try_from(index).unwrap_or(0);
            if let (Some((_, info)), Some(playing)) =
                (self.picture.kept.get(at), self.picture.playback.as_mut())
            {
                let info = FrameInfo { index, count: Some(count), ..*info };
                if !playing.ends_with(next, info) {
                    self.picture.ahead = Some(Ahead::Kept(at, info));
                }
            }
            return Ok(());
        }
        let (mut params, _drawn) = self.job(display.layout(), shown.size(), false);
        params.frame = Some(next);
        let frame = display.stage(shown)?;
        let (frame, outcome) = decoder.render(params, frame)?;
        let Some(playing) = self.picture.playback.as_mut() else { return Ok(()) };
        match outcome.frame {
            Some(drawn) if outcome.failed.is_none() => {
                if !playing.ends_with(next, drawn) {
                    self.picture.ahead = Some(Ahead::Drawn(frame, drawn));
                }
            }
            // A frame that cannot be drawn ends the playback on the frame showing.
            Some(_) | None => playing.stopped = true,
        }
        Ok(())
    }

    /// Keeps the frame showing on the server, if it is the next the cache lacks (the first pass
    /// fills it in order) and the frames still fit [`KEEP_BUDGET`]; one too many empties it.
    fn keep_showing(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
    ) -> Result<(), ViewError> {
        let Some(showing) = self.picture.playback.as_ref().map(playback::Playback::info) else {
            return Ok(());
        };
        if !self.picture.keeping
            || usize::try_from(showing.index).ok() != Some(self.picture.kept.len())
        {
            return Ok(());
        }
        let each = usize::try_from(shown.size().pixels()).unwrap_or(usize::MAX).saturating_mul(4);
        if !fits_keep_budget(self.picture.kept.len().saturating_add(1), each) {
            self.forget_frames(display, shown)?;
            self.picture.keeping = false;
            return Ok(());
        }
        let kept = display.keep(shown)?;
        self.picture.kept.push((kept, showing));
        Ok(())
    }

    /// Empties the frame cache (the look changed, or another image is shown): every kept frame
    /// goes back to the server, and the next pass fills it again.
    fn forget_frames(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
    ) -> Result<(), ViewError> {
        self.picture.ahead = None;
        for (kept, _) in self.picture.kept.drain(..) {
            display.release(shown, kept)?;
        }
        self.picture.keeping = true;
        self.picture.kept_said = false;
        Ok(())
    }

    /// Presents the frame drawn ahead: its deadline has come.
    fn present_ahead(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        now: Instant,
    ) -> Result<(), ViewError> {
        // How late this present is against its deadline (measurement output only).
        let due = self.picture.playback.as_ref().and_then(playback::Playback::next_due);
        let drawn = match self.picture.ahead.take() {
            Some(Ahead::Drawn(frame, drawn)) => {
                display.present(shown, frame)?;
                drawn
            }
            Some(Ahead::Kept(at, drawn)) => {
                if let Some((kept, _)) = self.picture.kept.get(at) {
                    display.present_kept(shown, kept)?;
                }
                if !self.picture.kept_said {
                    self.picture.kept_said = true;
                    report_timeline(&format!(
                        "animation from kept frames={}",
                        self.picture.kept.len()
                    ));
                }
                drawn
            }
            None => return Ok(()),
        };
        if let Some(playing) = self.picture.playback.as_mut() {
            playing.shown(drawn, now);
            if let Some(due) = due {
                let late = Instant::now().saturating_duration_since(due).as_micros();
                report_timeline(&format!("animation frame {} late_us={late}", drawn.index));
            }
        }
        Ok(())
    }

    /// Button 1 down, dragged, up: panning a zoomed image.
    fn drag_event(&mut self, event: &UiEvent, window: Size) -> Step {
        let displayed = self.picture.image.map(|i| self.picture.view.display_size(i));
        match *event {
            UiEvent::Press { x, y, .. } => {
                self.picture.drag = self.picture.zoom.map(|z| ((x, y), z));
                Step::Nothing
            }
            UiEvent::Drag { x, y } => {
                let (Some(((sx, sy), z)), Some(d)) = (self.picture.drag, displayed) else {
                    return Step::Nothing;
                };
                self.picture.zoom = Some(z.panned(f64::from(x - sx), f64::from(y - sy), d, window));
                Step::Redraw
            }
            UiEvent::Release { .. } => {
                self.picture.drag = None;
                Step::Nothing
            }
            UiEvent::Close
            | UiEvent::Key { .. }
            | UiEvent::DoubleClick
            | UiEvent::Resized(_)
            | UiEvent::ClipboardRequest(_)
            | UiEvent::ClipboardLost
            | UiEvent::ClipboardSaved
            | UiEvent::Dropped(_) => Step::Nothing,
        }
    }

    /// Ctrl+C: takes the clipboard at once (one `SetSelectionOwner`) and starts encoding the
    /// image, at full resolution and as shown, on a worker through its own decode helper; a
    /// paste waits for it (docs/plan.md §4.8).
    fn copy(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
    ) -> Result<Step, ViewError> {
        let (Some(path), Some(image)) = (self.picture.path.clone(), self.picture.image) else {
            return Ok(Step::Nothing);
        };
        let note = if display.own_clipboard(shown)? {
            let (tx, rx) = mpsc::channel();
            let view = self.picture.view;
            // An animation copies the frame showing (paused on it, or as it plays).
            let frame = self.picture.playback.as_ref().map(|p| p.frame);
            std::thread::spawn(move || {
                // The viewer may have moved on: nothing to tell.
                if tx.send(encode_copy(path, view, frame)).is_err() {}
            });
            self.clip = Some(Clip { png: None, coming: Some(rx) });
            "copied"
        } else {
            "the clipboard could not be taken"
        };
        self.skipped.set(note.to_owned());
        let drawn = self.job(display.layout(), shown.size(), false).1;
        display.retitle(shown, &self.caption(self.picture.view.display_size(image), drawn))?;
        Ok(Step::Nothing)
    }

    /// Ctrl+V: the clipboard's image, shown as `<clipboard>` (docs/plan.md §4.8): `image/png`
    /// first, else any type the registry decodes, within a deadline and the file size limit.
    /// Left and Right then do nothing (there is no folder). With no image on the clipboard the
    /// image stays, and the title says so.
    fn paste(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
    ) -> Result<Step, ViewError> {
        // How long the clipboard's owner, another client, may take to hand the image over. The
        // viewer waits for it, so a hung owner freezes the window this long at most.
        const PASTE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);
        let data = if let Some(clip) = self.clip.as_mut() {
            // Our own copy: asking the server would ask ourselves, who are waiting.
            if let Some(rx) = clip.coming.take() {
                clip.png =
                    rx.recv_timeout(PASTE_DEADLINE).ok().and_then(Result::ok).map(Into::into);
            }
            clip.png.as_deref().map(<[u8]>::to_vec)
        } else {
            let until = Instant::now() + PASTE_DEADLINE;
            let offered = display.clipboard_targets(shown, until)?;
            match crate::paste::formats().into_iter().find(|f| offered.iter().any(|o| o == f)) {
                Some(format) => {
                    display.clipboard_fetch(shown, format, until, crate::paste::max_bytes())?
                }
                None => None,
            }
        };
        let held = data.filter(|d| !d.is_empty()).and_then(|d| crate::paste::Held::new(&d).ok());
        let Some(held) = held else {
            self.skipped.set("no image on the clipboard".to_owned());
            let caption = match self.picture.image {
                Some(image) => {
                    let drawn = self.job(display.layout(), shown.size(), false).1;
                    self.caption(self.picture.view.display_size(image), drawn)
                }
                None => title::for_error(&self.picture.name, "no image on the clipboard"),
            };
            display.retitle(shown, &caption)?;
            return Ok(Step::Nothing);
        };
        let path = held.path();
        self.pasted = Some(held);
        // A paste takes the window out of tiling, at its size (owner, 2026-12-16).
        self.tiled = false;
        self.untiled = None;
        // No folder for a pasted image.
        self.files.clear();
        self.nav = None;
        self.sniffing = None;
        self.title_name = Some("<clipboard>".to_owned());
        self.open(display, shown, decoder, &path)
    }

    /// Files dropped on the window (docs/plan.md §4.8): the first local one opens, through the
    /// usual path (the old image stays until the new one is whole), and Left/Right go through
    /// its folder, or through the files dropped if several. A drop of nothing local leaves the
    /// image, and the title says why.
    fn dropped(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        list: &[u8],
    ) -> Result<Step, ViewError> {
        let (paths, refused) = crate::drop::local_paths(list);
        let Some(first) = paths.first().cloned() else {
            let why =
                if refused { "only local files can be opened" } else { "nothing was dropped" };
            self.skipped.set(why.to_owned());
            let caption = match self.picture.image {
                Some(image) => {
                    let drawn = self.job(display.layout(), shown.size(), false).1;
                    self.caption(self.picture.view.display_size(image), drawn)
                }
                None => title::for_error(&self.picture.name, why),
            };
            display.retitle(shown, &caption)?;
            return Ok(Step::Nothing);
        };
        self.files = paths;
        self.nav = None;
        self.pasted = None;
        self.title_name = None;
        self.start_sniff();
        self.open(display, shown, decoder, &first)
    }

    /// Answers a request for the clipboard: the formats offered, or the PNG (waiting for the
    /// encoder if it has not finished, up to `COPY_DEADLINE`), or a refusal.
    fn answer_clipboard(
        &mut self,
        display: &mut Display,
        request: ClipboardRequest,
    ) -> Result<(), ViewError> {
        // The PNG encode of a large image may still be running when a paste asks for it; past
        // this the request is refused rather than the window frozen longer.
        const COPY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
        let png = match (request.wants(), self.clip.as_mut()) {
            (Wanted::Png, Some(clip)) => {
                if let Some(rx) = clip.coming.take() {
                    clip.png =
                        rx.recv_timeout(COPY_DEADLINE).ok().and_then(Result::ok).map(Into::into);
                }
                clip.png.clone()
            }
            (Wanted::Targets | Wanted::Other, _) | (Wanted::Png, None) => None,
        };
        display.answer_clipboard(request, png)?;
        Ok(())
    }

    /// On close, while holding the clipboard: the clipboard manager, if one runs, is asked to
    /// take a copy, and its requests are answered until it has, or `HANDOVER_DEADLINE` passes.
    /// Without a manager the copy goes with the window (the X11 model).
    fn hand_over_clipboard(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
    ) -> Result<(), ViewError> {
        // How long closing may wait for the clipboard manager to take the copy: the window is
        // already asked to go, so the wait is kept short.
        const HANDOVER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);
        if self.clip.is_none() || !display.hand_over_clipboard(shown)? {
            return Ok(());
        }
        let until = Instant::now() + HANDOVER_DEADLINE;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match display.next_event_within(shown, left)? {
                Some(UiEvent::ClipboardRequest(request)) => {
                    self.answer_clipboard(display, request)?;
                }
                Some(UiEvent::ClipboardSaved | UiEvent::ClipboardLost) | None => return Ok(()),
                Some(_) => {}
            }
        }
    }

    /// Space: the animation paused, or playing again; the title says which.
    fn toggle_pause(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
    ) -> Result<Step, ViewError> {
        if let (Some(playing), Some(image)) = (self.picture.playback.as_mut(), self.picture.image) {
            playing.toggle_pause(Instant::now());
            let drawn = self.job(display.layout(), shown.size(), false).1;
            display.retitle(shown, &self.caption(self.picture.view.display_size(image), drawn))?;
        }
        Ok(Step::Nothing)
    }

    /// `.` or `,`: the next or previous frame, paused.
    fn step_frame(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        forward: bool,
    ) -> Result<Step, ViewError> {
        if let Some(target) = self.picture.playback.as_ref().and_then(|p| p.step_target(forward)) {
            self.show_frame(display, shown, decoder, target)?;
        }
        Ok(Step::Nothing)
    }

    /// Shows frame `n` of the animation now (a step), paused, with the title saying where.
    fn show_frame(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        n: u32,
    ) -> Result<(), ViewError> {
        self.picture.ahead = None;
        let (mut params, drawn) = self.job(display.layout(), shown.size(), false);
        // A kept frame is shown as it is: no render, and no replay from frame 0 to step back.
        let count = self.picture.playback.as_ref().and_then(|p| p.count);
        let index = count.map_or(n, |c| n.checked_rem(c).unwrap_or(0));
        if let (Some((kept, info)), Some(image)) = (
            self.picture.kept.get(usize::try_from(index).unwrap_or(usize::MAX)),
            self.picture.image,
        ) {
            let info = FrameInfo { index, count, ..*info };
            if let Some(playing) = self.picture.playback.as_mut() {
                playing.paused = true;
                playing.jumped(info, Instant::now());
            }
            display.retitle(shown, &self.caption(self.picture.view.display_size(image), drawn))?;
            display.present_kept(shown, kept)?;
            report_timeline(&format!("stepped to kept frame {index}"));
            return Ok(());
        }
        params.frame = Some(n);
        let frame = display.stage(shown)?;
        let (frame, outcome) = decoder.render(params, frame)?;
        let (Some(info), None, Some(image)) = (outcome.frame, outcome.failed, self.picture.image)
        else {
            return Ok(());
        };
        if let Some(playing) = self.picture.playback.as_mut() {
            playing.paused = true;
            playing.jumped(info, Instant::now());
        }
        display.retitle(shown, &self.caption(self.picture.view.display_size(image), drawn))?;
        display.present(shown, frame)?;
        Ok(())
    }

    /// What `event` asks for, with the zoom and view changed accordingly.
    fn handle(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        event: UiEvent,
    ) -> Result<Step, ViewError> {
        let window = shown.size();
        let displayed = self.picture.image.map(|i| self.picture.view.display_size(i));
        let centre = (f64::from(window.width()) / 2.0, f64::from(window.height()) / 2.0);
        let scale = |z: Option<Zoom>| match (z, displayed) {
            (Some(z), _) => z.scale,
            (None, Some(d)) => zoom::fit_scale(d, window),
            (None, None) => 1.0,
        };
        let zoom_to = |s: &mut Self, factor_or_scale: f64, absolute: bool, at: (f64, f64)| {
            if s.tiled {
                return Step::Nothing;
            }
            if let Some(d) = displayed {
                let zoom = s.picture.zoom;
                let target = if absolute { factor_or_scale } else { scale(zoom) * factor_or_scale };
                s.picture.zoom = Zoom::about(zoom, target, at, d, window);
            }
            Step::Redraw
        };
        let action = match event {
            UiEvent::Close => Some(closed_by("the window manager")),
            UiEvent::ClipboardRequest(request) => {
                return self.answer_clipboard(display, request).map(|()| Step::Nothing);
            }
            UiEvent::ClipboardLost => {
                self.clip = None;
                return Ok(Step::Nothing);
            }
            UiEvent::ClipboardSaved => return Ok(Step::Nothing),
            UiEvent::Dropped(list) => return self.dropped(display, shown, decoder, &list),
            UiEvent::Key { keysym, ctrl } => key_action(keysym, ctrl),
            UiEvent::DoubleClick => Some(Action::ToggleFullscreen),
            UiEvent::Resized(_) => return Ok(Step::Redraw),
            // The wheel zooms about the pointer, with or without Ctrl: "zoom in right here"
            // (owner, M7; it used to step through the folder).
            UiEvent::Press { button: b @ (4 | 5), x, y, .. } => {
                let factor = if b == 4 { zoom::STEP } else { 1.0 / zoom::STEP };
                return Ok(zoom_to(self, factor, false, (f64::from(x), f64::from(y))));
            }
            UiEvent::Press { button: 1, .. }
            | UiEvent::Drag { .. }
            | UiEvent::Release { button: 1 } => {
                return Ok(self.drag_event(&event, window));
            }
            UiEvent::Press { .. } | UiEvent::Release { .. } => None,
        };
        // Zooming by key is about the pointer when it is in the window, else the centre.
        let mut pointer = || -> Result<(f64, f64), ViewError> {
            let at = display.pointer(shown)?;
            Ok(at.map_or(centre, |(x, y)| (f64::from(x), f64::from(y))))
        };
        Ok(match action {
            None => Step::Nothing,
            Some(Action::LeaveFullscreen) if self.restore.is_none() => Step::Nothing,
            Some(Action::Close) => Step::Close,
            Some(Action::Copy) => self.copy(display, shown)?,
            Some(Action::Paste) => self.paste(display, shown, decoder)?,
            Some(Action::View(key)) => {
                // A flip or a turn fits the image again inside the unchanged window (§4.5).
                self.picture.zoom = None;
                self.picture.view = key.apply(self.picture.view);
                Step::Redraw
            }
            Some(Action::ToggleFullscreen | Action::LeaveFullscreen) => {
                self.fullscreen(display, shown, decoder)?;
                Step::Nothing
            }
            Some(Action::ToggleTile) => self.tile(display, shown, decoder)?,
            Some(Action::TogglePause) => self.toggle_pause(display, shown)?,
            Some(Action::StepFrame { forward }) => {
                self.step_frame(display, shown, decoder, forward)?
            }
            // Tiles are at 1:1: zoom and pan wait until tiling ends.
            Some(
                Action::Fit
                | Action::ActualSize
                | Action::ZoomIn
                | Action::ZoomOut
                | Action::Pan(..),
            ) if self.tiled => Step::Nothing,
            Some(Action::Fit) => {
                self.picture.zoom = None;
                Step::Redraw
            }
            Some(Action::ActualSize) => zoom_to(self, 1.0, true, pointer()?),
            Some(Action::ZoomIn) => zoom_to(self, zoom::STEP, false, pointer()?),
            Some(Action::ZoomOut) => zoom_to(self, 1.0 / zoom::STEP, false, pointer()?),
            Some(Action::Navigate(way)) => self.navigate(display, shown, decoder, way)?,
            // Right and Left go to the next and previous image when not zoomed (§4.5).
            Some(Action::Pan(dx, 0)) if self.picture.zoom.is_none() => {
                let way = if dx > 0 { folder::Step::Previous } else { folder::Step::Next };
                self.navigate(display, shown, decoder, way)?
            }
            Some(Action::Pan(dx, dy)) => match (self.picture.zoom, displayed) {
                (Some(z), Some(d)) => {
                    let (ex, ey) =
                        (f64::from(window.width()) / 8.0, f64::from(window.height()) / 8.0);
                    self.picture.zoom =
                        Some(z.panned(f64::from(dx) * ex, f64::from(dy) * ey, d, window));
                    Step::Redraw
                }
                _ => Step::Nothing,
            },
        })
    }

    /// The next, previous, first or last image of the navigation set, listed now if it has not
    /// been. Nothing for a pattern, or when no other file is an image.
    fn navigate(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        way: folder::Step,
    ) -> Result<Step, ViewError> {
        if self.files.is_empty() {
            return Ok(Step::Nothing);
        }
        let files = &self.files;
        let nav = self.nav.get_or_insert_with(|| Navigation::new(files));
        // A file deleted since the listing is passed by, and the title says so (§4.5).
        let mut way = way;
        for _ in 0..=self.files.len().max(nav.entry_count()) {
            let Some(path) = nav.step(way) else { return Ok(Step::Nothing) };
            if std::fs::metadata(&path).is_ok() {
                return self.open(display, shown, decoder, &path);
            }
            nav.forget_current();
            let gone = title::display_name(path.file_name().unwrap_or(path.as_os_str()));
            self.skipped.set(format!("{gone} was deleted"));
            // First and Last keep going the same way from where they stopped.
            way = match way {
                folder::Step::First | folder::Step::Next => folder::Step::Next,
                folder::Step::Last | folder::Step::Previous => folder::Step::Previous,
            };
        }
        Ok(Step::Nothing)
    }

    /// Shows the image at `path` in the window as it is (its size kept, the image fitted; view
    /// and zoom start afresh), through a new decoder. The old frame stays until the new one is
    /// whole (goal 2). A file that fails shows the error frame, its reason in the title, and
    /// Left/Right go on past it.
    fn open(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        path: &std::path::Path,
    ) -> Result<Step, ViewError> {
        let name = self
            .title_name
            .take()
            .unwrap_or_else(|| title::display_name(path.file_name().unwrap_or(path.as_os_str())));
        // Drawn ahead for this window (and not tiled, which the neighbours never are): shown
        // at once; the image then gets its own decoder for zoom, resize and the like.
        let window = shown.size();
        if !self.tiled
            && let Some(ready) = self.prefetch.take(path, window)
        {
            self.opening = None;
            let file = Some(path.to_path_buf());
            let next = Picture::new(name, file, Some(ready.image), ready.note, ready.first);
            self.show_picture(display, shown, next)?;
            display.stage_ready(shown, window, ready.server_fd)?;
            let drawn = fit(ready.image, window);
            display.retitle(shown, &self.caption(ready.image, drawn))?;
            display.present(shown, ready.frame)?;
            *decoder = Decoder::spawn(Source::File(path.to_path_buf()));
            if matches!(decoder.probed(), Probed::Failed(_)) {
                self.picture.image = None;
            }
            self.prefetch_neighbours(display, shown);
            report_navigation(true);
            return Ok(Step::Nothing);
        }
        // Not drawn ahead: opened on a worker, the old frame staying meanwhile (plan §4.7).
        self.start_opening(display, path.to_path_buf(), name, window);
        Ok(Step::Nothing)
    }

    /// `next` takes the place of the picture shown, whose kept frames go back to the server.
    fn show_picture(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        next: Picture,
    ) -> Result<(), ViewError> {
        self.forget_frames(display, shown)?;
        self.picture = next;
        Ok(())
    }

    /// Opens `path` on a worker at `window` (replacing any opening still under way, whose worker
    /// finishes and is discarded).
    fn start_opening(
        &mut self,
        display: &Display,
        path: std::path::PathBuf,
        name: String,
        window: Size,
    ) {
        let request = opening::Request {
            path,
            name,
            window,
            layout: display.layout(),
            margin: self.config.background,
            transparency: self.config.transparency.clone(),
            tiled: self.tiled,
            tile_max: self.config.tile_max,
        };
        let (tx, rx) = mpsc::channel();
        let job = request.clone();
        // Started here, on the main thread, and only probed and drawn on the worker: a helper
        // dies with the thread that started it (opening::open).
        let decoder = Decoder::spawn(Source::File(request.path.clone()));
        std::thread::spawn(move || {
            // The viewer may have moved on: nothing to tell.
            if tx.send(opening::open(job, decoder)).is_err() {}
        });
        self.opening = Some(Opening { request, since: Instant::now(), said: false, rx });
    }

    /// Takes an opened image if it has come: shown whole, at once, with its decoder kept. One
    /// opened for another window size is opened again at this one. A slow opening is said in
    /// the title after `SAY_OPENING`.
    fn poll_opening(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
    ) -> Result<(), ViewError> {
        // An open that finishes sooner never changes the title, so quick opens do not flash it.
        const SAY_OPENING: std::time::Duration = std::time::Duration::from_millis(200);
        let Some(pending) = &mut self.opening else { return Ok(()) };
        let opened = match pending.rx.try_recv() {
            Ok(Some(opened)) => opened,
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                self.opening = None;
                return Ok(());
            }
            Err(mpsc::TryRecvError::Empty) => {
                if !pending.said && pending.since.elapsed() >= SAY_OPENING {
                    pending.said = true;
                    let what = format!("opening {}", pending.request.name);
                    let caption = match self.picture.image {
                        Some(image) => {
                            let drawn = self.job(display.layout(), shown.size(), false).1;
                            format!(
                                "{} — {what}",
                                self.caption(self.picture.view.display_size(image), drawn)
                            )
                        }
                        None => title::for_error(&self.picture.name, &what),
                    };
                    display.retitle(shown, &caption)?;
                }
                return Ok(());
            }
        };
        self.opening = None;
        let window = shown.size();
        let request = opened.request.clone();
        if request.window != window {
            self.start_opening(display, request.path, request.name, window);
            return Ok(());
        }
        report_navigation(false);
        let next =
            Picture::new(request.name, Some(request.path), opened.image, opened.note, opened.first);
        self.show_picture(display, shown, next)?;
        self.tiled = opened.tiled;
        let caption = match (&opened.failed, self.picture.image) {
            (None, Some(image)) => {
                let drawn = self.job(display.layout(), window, false).1;
                self.caption(self.picture.view.display_size(image), drawn)
            }
            (Some(reason), _) => title::for_error(&self.picture.name, reason),
            (None, None) => title::for_error(&self.picture.name, "nothing to show"),
        };
        display.stage_ready(shown, window, opened.server_fd)?;
        display.retitle(shown, &caption)?;
        display.present(shown, opened.frame)?;
        *decoder = opened.decoder;
        self.prefetch_neighbours(display, shown);
        Ok(())
    }

    /// Starts drawing the next and previous images ahead, fitted to the window as it is.
    fn prefetch_neighbours(&mut self, display: &Display, shown: &cartouche_display::Shown) {
        if self.files.is_empty() {
            return;
        }
        let files = &self.files;
        let nav = self.nav.get_or_insert_with(|| Navigation::new(files));
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        for way in [folder::Step::Next, folder::Step::Previous] {
            if let Some(p) = nav.peek(way)
                && !paths.contains(&p)
            {
                paths.push(p);
            }
        }
        let look = prefetch::Look {
            window: shown.size(),
            layout: display.layout(),
            margin: self.config.background,
            transparency: self.config.transparency.clone(),
        };
        self.prefetch.start(&paths, &look);
    }

    /// Enters fullscreen, or leaves it for the size the window had: the frame for the new size is
    /// rendered first and pre-staged as the background (docs/plan.md §4.2), so the resize itself
    /// paints the right pixels. A render that fails changes nothing.
    fn fullscreen(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
    ) -> Result<(), ViewError> {
        let (target, on) = match self.restore {
            Some(size) => (size, false),
            None => (display.monitor_size(shown)?, true),
        };
        let before = shown.size();
        if self.restage(display, shown, decoder, target, Some(on))? {
            self.restore = on.then_some(before);
        }
        Ok(())
    }

    /// Tiling on or off (docs/plan.md §4.5). On: the window doubles on both axes (within the
    /// client area) to show a 2×2 grid, pre-staged like fullscreen; in fullscreen it only
    /// redraws. Off: back to the size before. An image at or above `tile_max` is not tiled, and
    /// the title says why.
    fn tile(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
    ) -> Result<Step, ViewError> {
        let window = shown.size();
        let Some(displayed) = self.picture.image.map(|i| self.picture.view.display_size(i)) else {
            return Ok(Step::Nothing);
        };
        // Maximized or fullscreen, the window manager owns the size and refuses another (owner's
        // test, M7: tiling a maximized window asked to shrink it, was refused, and showed
        // nothing): tiling then changes only what is drawn.
        let managed = self.restore.is_some() || display.size_is_managed(shown)?;
        if self.tiled {
            self.tiled = false;
            return Ok(match self.untiled.take().filter(|s| *s != window) {
                Some(size) if !managed => {
                    if !self.restage(display, shown, decoder, size, None)? {
                        self.tiled = true;
                    }
                    Step::Nothing
                }
                _ => Step::Redraw,
            });
        }
        let max = self.config.tile_max;
        if !max.admits(displayed) {
            let why = format!("too large to tile (tile_max {}×{})", max.width, max.height);
            let drawn = zoom::layout(self.picture.zoom, displayed, window).0.image;
            display.retitle(shown, &format!("{} — {why}", self.caption(displayed, drawn)))?;
            return Ok(Step::Nothing);
        }
        self.picture.zoom = None;
        self.tiled = true;
        let Some(doubled) = tiled_size(window, self.area, managed) else {
            self.untiled = None;
            return Ok(Step::Redraw);
        };
        if self.restage(display, shown, decoder, doubled, None)? {
            self.untiled = Some(window);
        } else {
            self.tiled = false;
        }
        Ok(Step::Nothing)
    }

    /// Renders the window's content at `target` and pre-stages the change to it: fullscreen on
    /// or off (`Some`), or a plain resize (`None`). Returns false, changing nothing, if the
    /// render fails.
    fn restage(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        target: Size,
        fullscreen: Option<bool>,
    ) -> Result<bool, ViewError> {
        self.forget_frames(display, shown)?;
        let (params, drawn) = self.job(display.layout(), target, false);
        let frame = display.stage_at(shown, target)?;
        let (frame, outcome) = decoder.render(params, frame)?;
        // A failed render still changes the size: the frame is then the error frame and the title
        // says why. (It used to change nothing, which left the window stuck in fullscreen when
        // the render at the old size failed: owner's test, M7.)
        if let Some(reason) = outcome.failed {
            self.picture.image = None;
            display.retitle(shown, &title::for_error(&self.picture.name, &reason))?;
        } else if let Some(image) = self.picture.image {
            display.retitle(shown, &self.caption(self.picture.view.display_size(image), drawn))?;
        }
        match fullscreen {
            Some(on) => display.present_fullscreen(shown, frame, target, on)?,
            None => display.present_resized(shown, frame, target)?,
        }
        // The flicker gate's seam (tools/xtest-scenarios): stalled here, the viewer cannot
        // repaint on the resize's Expose, so what the window shows meanwhile is the server's
        // own doing: the pre-staged frame, or a gap if staging were broken. Unset in use.
        if let Some(stall) = probe_stall() {
            std::thread::sleep(stall);
        }
        Ok(true)
    }

    /// The render of the window's content at `window`: tiled, zoomed or fitted (the logo for an
    /// error window), and the size the image is drawn at, for the title.
    fn job(
        &self,
        layout: cartouche_format::PixelLayout,
        window: Size,
        fast: bool,
    ) -> (JobParams, Size) {
        let (plan, viewport, drawn) =
            match self.picture.image.map(|i| self.picture.view.display_size(i)) {
                None => (Plan { window, image: window }, None, window),
                Some(displayed) if self.tiled => (Plan { window, image: window }, None, displayed),
                Some(displayed) => {
                    let (plan, viewport) = zoom::layout(self.picture.zoom, displayed, window);
                    (plan, viewport, plan.image)
                }
            };
        let params = JobParams {
            plan,
            layout,
            margin: self.config.background,
            transparency: self.config.transparency.clone(),
            view: self.picture.view,
            fast,
            viewport,
            tiled: self.tiled && self.picture.image.is_some(),
            frame: self.picture.playback.as_ref().map(|p| p.frame),
        };
        (params, drawn)
    }

    /// Renders and shows the image with `view` in the window at its current size; `fast` for a
    /// drag step. The old frame stays until the new one is whole (goal 2); a render that fails
    /// keeps it, and the title says why. Returns whether the frame shown is soft.
    fn reshow(
        &mut self,
        display: &mut Display,
        shown: &mut cartouche_display::Shown,
        decoder: &mut Decoder,
        fast: bool,
    ) -> Result<bool, ViewError> {
        self.forget_frames(display, shown)?;
        let (params, drawn) = self.job(display.layout(), shown.size(), fast);
        let frame = display.stage(shown)?;
        let (frame, outcome) = decoder.render(params, frame)?;
        let Some(image) = self.picture.image else {
            // An error window: the logo again, at the new size.
            display.present(shown, frame)?;
            return Ok(false);
        };
        let displayed = self.picture.view.display_size(image);
        if let Some(reason) = outcome.failed {
            // The old frame stays; the staged one is released by the next stage.
            drop(frame);
            self.picture.image = None;
            display.retitle(shown, &format!("{} — {reason}", self.caption(displayed, drawn)))?;
            return Ok(false);
        }
        display.retitle(shown, &self.caption(displayed, drawn))?;
        display.present(shown, frame)?;
        Ok(outcome.soft)
    }

    /// The title for the image `displayed` (its full size as now turned) shown at `drawn`.
    fn caption(&self, displayed: Size, drawn: Size) -> String {
        let mut caption = title::for_image(&self.picture.name, displayed, drawn);
        for extra in [
            self.nav.as_ref().and_then(Navigation::position).map(|(at, of)| format!("{at}/{of}")),
            self.skipped.take_note(),
            title::view(self.picture.view),
            self.tiled.then(|| "tiled".to_owned()),
            self.picture.playback.as_ref().and_then(playback::Playback::title),
            self.picture.note.clone(),
            self.config_error.map(|e| format!("config error: {e}")),
        ]
        .into_iter()
        .flatten()
        {
            caption = format!("{caption} — {extra}");
        }
        caption
    }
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
    use cartouche_format::{Orientation, PixelLayout, Size};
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
            view: Orientation::Identity,
            fast: false,
            viewport: None,
            tiled: false,
            frame: None,
        }
    }

    fn is_background(frame: &mut FrameMemory) -> bool {
        frame.bytes_mut().as_chunks::<4>().0.iter().all(|px| *px == [3, 2, 1, 0xff])
    }

    #[test]
    fn tiling_doubles_within_the_area_never_shrinks_and_leaves_a_managed_size_alone() {
        let s = |w, h| Size::new(w, h).unwrap();
        let area = s(1910, 1046);
        assert_eq!(super::tiled_size(s(128, 128), area, false), Some(s(256, 256)));
        assert_eq!(
            super::tiled_size(s(1200, 300), area, false),
            Some(s(1910, 600)),
            "within the area"
        );
        // Maximized: wider than the client area (no side borders), and the window manager's.
        assert_eq!(super::tiled_size(s(1920, 1050), area, true), None, "managed: in place");
        // Maximized on one axis only: doubling could grow it, and still the size is the window
        // manager's.
        assert_eq!(
            super::tiled_size(s(1200, 300), area, true),
            None,
            "managed though it could grow"
        );
        assert_eq!(super::tiled_size(s(1920, 1050), area, false), None, "never smaller");
        assert_eq!(
            super::tiled_size(s(1920, 500), area, false),
            Some(s(1920, 1000)),
            "one axis grows"
        );
    }

    #[test]
    fn kept_frames_stay_within_their_budget() {
        // 96 MiB: 48 frames of 1024x512, not 49; a 4K window's frames, 3 but not 4.
        let each = 1024 * 512 * 4;
        assert!(super::fits_keep_budget(48, each));
        assert!(!super::fits_keep_budget(49, each));
        let four_k = 3840 * 2160 * 4;
        assert!(super::fits_keep_budget(3, four_k));
        assert!(!super::fits_keep_budget(4, four_k));
    }

    #[test]
    fn a_failed_probe_never_reaches_the_helper_and_the_frame_is_the_background() {
        // A garbled probe answer; the stand-in would then wait for the frame for 30 s.
        let mut d = stand_in("printf '\\001\\000\\000\\000\\377' >&0; exec sleep 30");
        assert!(matches!(d.probed(), Probed::Failed(_)));
        assert!(matches!(d, Decoder::Failed), "the helper is gone after a failed probe");
        let started = std::time::Instant::now();
        let (mut frame, outcome) = d.render(params(), garbage_frame()).unwrap();
        assert!(matches!(d, Decoder::Failed), "no helper outlives a failure");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(outcome.failed.is_none(), "the probe's failure is already the title");
        assert!(is_background(&mut frame));
    }

    #[test]
    fn a_helper_that_dies_mid_render_leaves_the_background_not_its_scribbles() {
        // A valid probe answer (64x48), then exit instead of rendering.
        let mut d = stand_in(
            "printf '\\013\\000\\000\\000\\001\\100\\000\\000\\000\\060\\000\\000\\000\\000\\011' >&0; exit 0",
        );
        assert!(matches!(d.probed(), Probed::Image { .. }));
        let (mut frame, outcome) = d.render(params(), garbage_frame()).unwrap();
        assert!(matches!(d, Decoder::Failed), "no helper outlives a failure");
        assert_eq!(outcome.failed.as_deref(), Some("the decoder crashed"));
        assert!(is_background(&mut frame));
    }
}
