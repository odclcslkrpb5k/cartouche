//! Neighbours rendered ahead (docs/plan.md §4.5, §4.7): after an image is shown, the next and
//! previous images are decoded and drawn, fitted to the window as it is, on worker threads, so
//! Right and Left can show them at once. Each worker drops its decoder when its frame is drawn:
//! neighbours are held at display size only, within [`BUDGET`]. The helpers drawing them are
//! counted too, within [`HELPER_BUDGET`], until each has finished, including those the viewer
//! has moved past.

use super::Decoder;
use crate::config::Transparency;
use crate::decode::{FrameInfo, JobParams, Probed, Source};
use cartouche_display::FrameMemory;
use cartouche_format::{Orientation, PixelLayout, Size};
use cartouche_pipeline::{Plan, fit};
use rustix::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

/// The most memory neighbours' frames may take, ready or being drawn (docs/plan.md §4.5's
/// budget: two 1920×1080 frames are 16 MiB; a 4K window's two are 64 MiB).
pub(super) const BUDGET: usize = 64 << 20;

/// The most memory the helpers drawing neighbours may take at once (owner, 2026-12-21): both
/// neighbours of a 24 MP photo fit; an image of 50 MP or more is decoded when it is reached.
pub(super) const HELPER_BUDGET: usize = 512 << 20;

/// A helper's own memory before it reads the file: 3.5 MiB measured (maximum resident size of
/// `cartouche --decode-helper pattern 10x10`, 2026-12-21).
const HELPER_BASE: usize = 4 << 20;
// Never below the measurement.
const _: () = assert!(HELPER_BASE >= 3584 << 10);

/// What the helpers drawing neighbours take, in bytes, shared by every worker, past or present.
#[derive(Clone, Debug, Default)]
pub(super) struct Spend(Arc<AtomicUsize>);

/// Bytes charged to a [`Spend`], given back when dropped.
#[derive(Debug)]
pub(super) struct Charge {
    spend: Spend,
    bytes: usize,
}

impl Spend {
    /// Charges `bytes` if the total stays within [`HELPER_BUDGET`]; `None` if it would not.
    pub(super) fn charge(&self, bytes: usize) -> Option<Charge> {
        self.take(bytes).then(|| Charge { spend: self.clone(), bytes })
    }

    /// Adds `bytes` if the total stays within [`HELPER_BUDGET`].
    fn take(&self, bytes: usize) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |spent| {
                spent.checked_add(bytes).filter(|&total| total <= HELPER_BUDGET)
            })
            .is_ok()
    }

    /// The bytes charged now.
    #[cfg(test)]
    pub(super) fn spent(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }
}

impl Charge {
    /// Charges `more` to the same spend, or gives back nothing and returns `false`.
    fn grow(&mut self, more: usize) -> bool {
        let taken = self.spend.take(more);
        if taken {
            self.bytes = self.bytes.saturating_add(more);
        }
        taken
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        // Never below zero: every byte given back was charged by this charge.
        let give = |spent: usize| spent.checked_sub(self.bytes);
        if self.spend.0.try_update(Ordering::AcqRel, Ordering::Acquire, give).is_err() {}
    }
}

/// What a helper takes at most for an image of `image` pixels, besides its file, base and frame.
/// The image's own pixels are counted, not the hint's, so one decoded smaller is overcounted.
fn helper_bytes(image: Size, pixel_bytes: u8) -> usize {
    usize::try_from(image.pixels()).unwrap_or(usize::MAX).saturating_mul(pixel_bytes.into())
}

/// What a frame drawn ahead needs besides its file: the window and the frame's look.
#[derive(Clone, Debug)]
pub(super) struct Look {
    pub(super) window: Size,
    pub(super) layout: PixelLayout,
    pub(super) margin: [u8; 3],
    pub(super) transparency: Transparency,
}

/// A neighbour drawn ahead: its frame (the memfd shared with the server, for
/// `Display::stage_ready`), the image's size, and the underlay's note if any.
#[derive(Debug)]
pub(super) struct Ready {
    pub(super) image: Size,
    pub(super) frame: FrameMemory,
    pub(super) server_fd: OwnedFd,
    pub(super) note: Option<String>,
    /// For an animation: its first frame, drawn here.
    pub(super) first: Option<FrameInfo>,
}

/// How a neighbour is drawn: [`render_ahead`] in use; a fake in tests.
pub(super) type Render = fn(&Path, &Look, &Spend) -> Option<Ready>;

/// One neighbour, being drawn or drawn.
struct Slot {
    path: PathBuf,
    window: Size,
    done: mpsc::Receiver<Option<Ready>>,
}

/// The neighbours drawn ahead.
pub(super) struct Prefetch {
    slots: Vec<Slot>,
    render: Render,
    /// What the helpers take, shared with every worker started.
    spend: Spend,
}

/// The bytes one frame of `window` takes.
fn frame_bytes(window: Size) -> usize {
    usize::try_from(window.pixels()).unwrap_or(usize::MAX).saturating_mul(4)
}

impl Prefetch {
    pub(super) fn new(render: Render) -> Self {
        Self { slots: Vec::new(), render, spend: Spend::default() }
    }

    /// Draws `paths` ahead at `look`. Neighbours already being drawn for this window are kept;
    /// any other is dropped (its worker finishes and is discarded). A neighbour that would take
    /// the frames past [`BUDGET`] is not started.
    pub(super) fn start(&mut self, paths: &[PathBuf], look: &Look) {
        self.slots.retain(|s| s.window == look.window && paths.contains(&s.path));
        let each = frame_bytes(look.window);
        for path in paths {
            if self.slots.iter().any(|s| s.path == *path) {
                continue;
            }
            if self.slots.len().saturating_add(1).saturating_mul(each) > BUDGET {
                break;
            }
            let (tx, rx) = mpsc::channel();
            let (render, file, how) = (self.render, path.clone(), look.clone());
            let spend = self.spend.clone();
            std::thread::spawn(move || {
                // The viewer may have moved on: nothing to tell.
                if tx.send(render(&file, &how, &spend)).is_err() {}
            });
            self.slots.push(Slot { path: path.clone(), window: look.window, done: rx });
        }
    }

    /// The frame drawn ahead for `path` at `window`, waiting for it if it is still being drawn
    /// (sooner than starting again); `None` if there is none, or it failed.
    pub(super) fn take(&mut self, path: &Path, window: Size) -> Option<Ready> {
        let i = self.slots.iter().position(|s| s.path == path && s.window == window)?;
        let slot = self.slots.swap_remove(i);
        slot.done.recv().ok().flatten()
    }

    /// The bytes the neighbours' frames take or will take (the budget's counter).
    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.slots.iter().map(|s| frame_bytes(s.window)).fold(0, usize::saturating_add)
    }
}

/// Draws `path` fitted to `look.window` through its own decoder, then drops the decoder (the
/// helper exits, and its decoded raster with it). The helper is charged to `spend` while it
/// lives: its file and base before it starts, its pixels once probed; a neighbour that does
/// not fit is not drawn (it is decoded when it is reached).
pub(super) fn render_ahead(path: &Path, look: &Look, spend: &Spend) -> Option<Ready> {
    draw_ahead(path, look, spend, Decoder::spawn)
}

/// [`render_ahead`] through the decoder `start` gives (a thread of this process in tests).
fn draw_ahead(
    path: &Path,
    look: &Look,
    spend: &Spend,
    start: fn(Source) -> Decoder,
) -> Option<Ready> {
    let file = usize::try_from(std::fs::metadata(path).ok()?.len()).unwrap_or(usize::MAX);
    // Declared before the decoder, so dropped after it: the helper is gone before its bytes are
    // given back.
    let mut charge = spend.charge(HELPER_BASE.saturating_add(file))?;
    let mut decoder = start(Source::File(path.to_path_buf()));
    let Probed::Image { shown, animated, pixel_bytes } = decoder.probed() else { return None };
    if !charge.grow(helper_bytes(shown, pixel_bytes)) {
        return None;
    }
    let plan = Plan { window: look.window, image: fit(shown, look.window) };
    let (memory, server_fd) = FrameMemory::new(frame_bytes(look.window)).ok()?;
    let params = JobParams {
        plan,
        layout: look.layout,
        margin: look.margin,
        transparency: look.transparency.clone(),
        view: Orientation::Identity,
        fast: false,
        viewport: None,
        tiled: false,
        frame: animated.then_some(0),
    };
    let (frame, outcome) = decoder.render(params, memory).ok()?;
    if outcome.failed.is_some() {
        return None;
    }
    Some(Ready { image: shown, frame, server_fd, note: outcome.note, first: outcome.frame })
}

#[cfg(test)]
mod tests {
    use super::{BUDGET, HELPER_BUDGET, Look, Prefetch, Ready, Spend};
    use crate::config::Transparency;
    use cartouche_display::FrameMemory;
    use cartouche_format::{PixelLayout, Size};
    use std::path::{Path, PathBuf};

    /// A fake neighbour: a frame of the window's size whose first byte is the name's length.
    #[expect(clippy::unnecessary_wraps, reason = "the Render signature")]
    fn fake(path: &Path, look: &Look, _: &Spend) -> Option<Ready> {
        let len = usize::try_from(look.window.pixels() * 4).unwrap();
        let (mut frame, server_fd) = FrameMemory::new(len).unwrap();
        frame.bytes_mut()[0] = u8::try_from(path.as_os_str().len()).unwrap();
        Some(Ready { image: look.window, frame, server_fd, note: None, first: None })
    }

    fn look(w: u32, h: u32) -> Look {
        Look {
            window: Size::new(w, h).unwrap(),
            layout: PixelLayout::Bgrx,
            margin: [0, 0, 0],
            transparency: Transparency::Checker,
        }
    }

    #[test]
    fn a_neighbour_is_taken_only_for_its_path_and_window() {
        let mut p = Prefetch::new(fake);
        let (a, bb) = (PathBuf::from("a"), PathBuf::from("bb"));
        p.start(&[a.clone(), bb.clone()], &look(64, 48));
        assert_eq!(p.bytes(), 2 * 64 * 48 * 4);
        assert!(p.take(&a, Size::new(65, 48).unwrap()).is_none(), "another window width");
        assert!(p.take(&a, Size::new(64, 49).unwrap()).is_none(), "another window height");
        let mut got = p.take(&bb, Size::new(64, 48).unwrap()).expect("drawn ahead");
        assert_eq!(got.frame.bytes_mut()[0], 2, "bb's frame, not a's");
        assert!(p.take(&bb, Size::new(64, 48).unwrap()).is_none(), "taken once");
        // A new window drops the old neighbours.
        p.start(std::slice::from_ref(&a), &look(80, 60));
        assert!(p.take(&a, Size::new(64, 48).unwrap()).is_none());
        assert!(p.take(&a, Size::new(80, 60).unwrap()).is_some());
    }

    #[test]
    fn neighbours_past_the_budget_are_not_drawn() {
        let mut p = Prefetch::new(fake);
        let paths = [PathBuf::from("a"), PathBuf::from("b")];
        // One 4096x2304 frame is 36 MiB: the second would pass 64 MiB.
        p.start(&paths, &look(4096, 2304));
        assert_eq!(p.bytes(), 4096 * 2304 * 4);
        assert!(p.bytes() <= BUDGET);
        // Too large for even one.
        p.start(&paths, &look(8192, 4608));
        assert_eq!(p.bytes(), 0);
    }

    #[test]
    fn helpers_are_charged_within_their_budget_until_dropped() {
        let spend = Spend::default();
        let mut a = spend.charge(HELPER_BUDGET - 10).expect("fits");
        assert!(spend.charge(11).is_none(), "one byte over");
        assert!(!a.grow(11), "one byte over, grown");
        assert_eq!(spend.spent(), HELPER_BUDGET - 10, "a refusal charges nothing");
        assert!(a.grow(10), "exactly to the budget");
        assert_eq!(spend.spent(), HELPER_BUDGET);
        assert!(spend.charge(1).is_none());
        drop(a);
        assert_eq!(spend.spent(), 0, "all of it given back, grown bytes too");
        let b = spend.charge(usize::MAX);
        assert!(b.is_none(), "an overflow is refused, not wrapped");
        let c = spend.charge(HELPER_BUDGET).expect("the whole budget");
        let clone = spend.clone();
        assert!(clone.charge(1).is_none(), "workers share one spend");
        drop(c);
        assert_eq!(clone.spent(), 0);
    }

    #[test]
    fn a_24_mp_photos_two_neighbours_fit_but_not_a_50_mp_ones() {
        let need = |w, h, file: usize| {
            super::HELPER_BASE + file + super::helper_bytes(Size::new(w, h).unwrap(), 9)
        };
        let spend = Spend::default();
        let next = spend.charge(need(6000, 4000, 30 << 20)).expect("24 MP next");
        let previous = spend.charge(need(6000, 4000, 30 << 20)).expect("24 MP previous");
        drop((next, previous));
        let big = spend.charge(need(8660, 5774, 30 << 20)).expect("one 50 MP");
        assert!(spend.charge(need(8660, 5774, 30 << 20)).is_none(), "not a second");
        drop(big);
    }

    #[test]
    fn no_helper_is_started_when_its_file_would_pass_the_budget() {
        let spend = Spend::default();
        let full = spend.charge(HELPER_BUDGET - super::HELPER_BASE).expect("fits");
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(super::render_ahead(&file, &look(64, 48), &spend).is_none());
        assert_eq!(spend.spent(), HELPER_BUDGET - super::HELPER_BASE, "nothing left charged");
        drop(full);
    }

    #[test]
    fn a_neighbour_is_drawn_only_if_its_pixels_fit_too() {
        // Each by its own format's figure: JPEG XL takes far more than PNG, and a film more than a still.
        for (name, pixel_bytes) in [
            ("png/grey16.png", 9),
            ("jxl/lossless.jxl", 30),
            ("avif/photo-420.avif", 18),
            ("anim/moving-avif.avif", 24),
        ] {
            fits_exactly(name, pixel_bytes);
        }
    }

    fn fits_exactly(name: &str, pixel_bytes: u8) {
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../formats/tests/fixtures").join(name);
        let len = usize::try_from(std::fs::metadata(&file).unwrap().len()).unwrap();
        let size = Size::new(64, 48).unwrap();
        let need = super::HELPER_BASE + len + super::helper_bytes(size, pixel_bytes);
        let thread = super::Decoder::thread;
        let spend = Spend::default();
        let others = spend.charge(HELPER_BUDGET - need + 1).expect("fits");
        assert!(super::draw_ahead(&file, &look(64, 48), &spend, thread).is_none(), "a byte short");
        assert_eq!(spend.spent(), HELPER_BUDGET - need + 1, "its file and base given back");
        drop(others);
        let others = spend.charge(HELPER_BUDGET - need).expect("fits");
        assert!(super::draw_ahead(&file, &look(64, 48), &spend, thread).is_some(), "exactly fits");
        assert_eq!(spend.spent(), HELPER_BUDGET - need, "all given back when drawn");
        drop(others);
    }
}
