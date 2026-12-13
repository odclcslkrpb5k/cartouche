//! The X11 adapter (docs/plan.md §4.1, §4.2). The only crate that will depend on x11rb (M1b);
//! cargo-deny's `wrappers` and tools/check-structure keep it so.

mod layout;

pub use layout::{ByteOrder, LayoutError, PixelLayout, VisualFormat};
