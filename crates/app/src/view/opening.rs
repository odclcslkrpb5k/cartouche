//! Opening an image that was not drawn ahead, off the main thread (docs/plan.md §4.7: the main
//! thread never blocks on a file or a decode): a worker probes it and draws its first frame at
//! the window's size through its own decode helper, and hands both back. Meanwhile the old frame
//! stays and the window keeps answering.

use super::Decoder;
use crate::config::{TileMax, Transparency};
use crate::decode::{FrameInfo, JobParams, Probed};
use cartouche_display::FrameMemory;
use cartouche_format::{Orientation, PixelLayout, Size};
use cartouche_pipeline::{Plan, fit};
use rustix::fd::OwnedFd;
use std::path::PathBuf;

/// What to open, and how its first frame is drawn.
#[derive(Clone, Debug)]
pub(super) struct Request {
    pub(super) path: PathBuf,
    /// The name for the title.
    pub(super) name: String,
    pub(super) window: Size,
    pub(super) layout: PixelLayout,
    pub(super) margin: [u8; 3],
    pub(super) transparency: Transparency,
    /// Tiled, if the image admits it.
    pub(super) tiled: bool,
    pub(super) tile_max: TileMax,
}

/// An image opened: its first frame (the error frame if it failed, and why), and the decoder
/// that drew it, kept for zoom, resize and the rest.
pub(super) struct Opened {
    pub(super) request: Request,
    /// `None` if it failed.
    pub(super) image: Option<Size>,
    pub(super) failed: Option<String>,
    pub(super) note: Option<String>,
    /// For an animation: its first frame.
    pub(super) first: Option<FrameInfo>,
    pub(super) tiled: bool,
    pub(super) frame: FrameMemory,
    pub(super) server_fd: OwnedFd,
    pub(super) decoder: Decoder,
}

/// Opens `request` (on a worker): `None` only if no frame memory could be made.
///
/// `decoder` is started by the caller, on the main thread: the helper dies with the *thread*
/// that started it (its parent-death signal, `PR_SET_PDEATHSIG`, follows the thread), so one
/// started here would be killed when this worker ends, and the image could not be drawn again
/// (owner's test, 2026-12-16: paste, then `t`, said "the decoder crashed").
pub(super) fn open(request: Request, mut decoder: Decoder) -> Option<Opened> {
    let (image, animated, mut failed) = match decoder.probed() {
        Probed::Image { shown, animated, .. } => (Some(shown), animated, None),
        Probed::Failed(reason) => (None, false, Some(reason)),
    };
    let window = request.window;
    let tiled = request.tiled && image.is_some_and(|i| request.tile_max.admits(i));
    let plan = match image {
        Some(i) if !tiled => Plan { window, image: fit(i, window) },
        Some(_) | None => Plan { window, image: window },
    };
    let len = usize::try_from(window.pixels()).ok()?.checked_mul(4)?;
    let (memory, server_fd) = FrameMemory::new(len).ok()?;
    let params = JobParams {
        plan,
        layout: request.layout,
        margin: request.margin,
        transparency: request.transparency.clone(),
        view: Orientation::Identity,
        fast: false,
        viewport: None,
        tiled,
        frame: animated.then_some(0),
    };
    // A decoder that fails draws the error frame into it (Decoder::render).
    let (frame, outcome) = decoder.render(params, memory).ok()?;
    failed = failed.or(outcome.failed);
    Some(Opened {
        image: if failed.is_some() { None } else { image },
        failed,
        note: outcome.note,
        first: outcome.frame,
        tiled,
        frame,
        server_fd,
        decoder,
        request,
    })
}
