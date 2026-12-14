//! Plans, decodes and renders frames (docs/plan.md §4). Knows nothing of X: `display` is the
//! only crate that speaks the protocol.
//!
//! This crate handles sizes taken from outside data, so it carries the no-panic lint block
//! (docs/plan.md §7); `tools/check-structure` requires it verbatim.
#![deny(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::string_slice,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

mod contain;
mod pattern;
mod plan;
mod pyramid;
mod render;

pub use contain::{Panicked, contain};
pub use pattern::{
    FrameSizeMismatch, frame_len, pattern_rgb, render_background, render_error, render_pattern,
};
pub use plan::{MinSize, Plan, fit, plan, stored_target};
pub use pyramid::Pyramid;
pub use render::{
    Backdrop, CHECKER_SIDE, RenderError, Rendered, Underlay, Viewport, orient, render_image,
    render_tiled, render_view,
};
