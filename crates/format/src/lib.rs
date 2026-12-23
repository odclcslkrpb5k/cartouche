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
mod bytes;
mod image;
mod layout;
mod meter;
mod orientation;
mod size;

pub use animation::{Animation, Frame, Passes, clamp_delay};
pub use bytes::ByteReader;
pub use image::{Channels, Extent, Format, FormatError, ImageInfo, Limits, Magic, Raster};
pub use layout::PixelLayout;
pub use meter::{Meter, TOO_MUCH_WORK, fits, reserved, units, zeroed};
pub use orientation::Orientation;
pub use size::Size;
