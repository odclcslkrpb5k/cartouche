//! Neighbours rendered ahead (docs/plan.md §4.5, §4.7): after an image is shown, the next and
//! previous images are decoded and drawn, fitted to the window as it is, on worker threads, so
//! Right and Left can show them at once. Each worker drops its decoder when its frame is drawn:
//! neighbours are held at display size only, within [`BUDGET`].

use super::Decoder;
use crate::config::Transparency;
use crate::decode::{FrameInfo, JobParams, Probed, Source};
use cartouche_display::FrameMemory;
use cartouche_format::{Orientation, PixelLayout, Size};
use cartouche_pipeline::{Plan, fit};
use rustix::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// The most memory neighbours' frames may take, ready or being drawn (docs/plan.md §4.5's
/// budget: two 1920×1080 frames are 16 MiB; a 4K window's two are 64 MiB).
pub(super) const BUDGET: usize = 64 << 20;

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
pub(super) type Render = fn(&Path, &Look) -> Option<Ready>;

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
}

/// The bytes one frame of `window` takes.
fn frame_bytes(window: Size) -> usize {
    usize::try_from(window.pixels()).unwrap_or(usize::MAX).saturating_mul(4)
}

impl Prefetch {
    pub(super) fn new(render: Render) -> Self {
        Self { slots: Vec::new(), render }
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
            std::thread::spawn(move || {
                // The viewer may have moved on: nothing to tell.
                if tx.send(render(&file, &how)).is_err() {}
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
/// helper exits, and its decoded raster with it).
pub(super) fn render_ahead(path: &Path, look: &Look) -> Option<Ready> {
    let mut decoder = Decoder::spawn(Source::File(path.to_path_buf()));
    let Probed::Image { shown, animated } = decoder.probed() else { return None };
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
    use super::{BUDGET, Look, Prefetch, Ready};
    use crate::config::Transparency;
    use cartouche_display::FrameMemory;
    use cartouche_format::{PixelLayout, Size};
    use std::path::{Path, PathBuf};

    /// A fake neighbour: a frame of the window's size whose first byte is the name's length.
    #[expect(clippy::unnecessary_wraps, reason = "the Render signature")]
    fn fake(path: &Path, look: &Look) -> Option<Ready> {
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
}
