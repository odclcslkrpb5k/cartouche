//! Types shared by every image format and by the pipeline (docs/plan.md §5).
//!
//! This crate reads outside data from M2 on, so it carries the no-panic lint block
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

mod animation;
mod image;
mod layout;
mod orientation;
mod size;
mod threads;

pub use animation::{Animation, Frame, Passes, clamp_delay};
pub use image::{
    Channels, Extent, Format, FormatError, ImageInfo, Limits, Magic, Raster, TOO_MUCH_WORK,
    names_brand,
};
pub use layout::PixelLayout;
pub use orientation::Orientation;
pub use size::{Size, same_shape, shown_size};
pub use threads::threads;
