//! The X11 adapter (docs/plan.md §4.1, §4.2): the only crate that depends on x11rb. cargo-deny's
//! `wrappers` and tools/check-structure keep it so.

mod layout;
mod shm;
mod x11;

pub use layout::{ByteOrder, LayoutError, VisualFormat, layout_for};
pub use shm::FrameMemory;
pub use x11::{
    ClipboardRequest, Display, DisplayError, Extents, ExtentsSource, Kept, Pending, Shown, UiEvent,
    Wanted,
};
