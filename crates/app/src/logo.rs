//! Cartouche's logo for the error state (docs/plan.md §4.6): pre-rendered by tools/gen-logo from
//! assets/logo.svg and compiled in, so the error path needs no SVG renderer and no font.

use cartouche_format::{Channels, PixelLayout, Raster, Size};
use std::sync::LazyLock;

/// The rasters, largest first; a raster whose bytes do not match its size is left out (the
/// error frame is then the background alone, still correct).
static LOGOS: LazyLock<Vec<Raster>> = LazyLock::new(|| {
    [
        (256, &include_bytes!("../assets/logo-256.rgba")[..]),
        (128, &include_bytes!("../assets/logo-128.rgba")[..]),
    ]
    .into_iter()
    .filter_map(|(side, bytes)| {
        Raster::new(Size::new(side, side)?, Channels::Rgba, bytes.to_vec()).ok()
    })
    .collect()
});

/// The error frame for a `window`: the logo centred on `background`.
pub(crate) fn render(layout: PixelLayout, background: [u8; 3], window: Size, frame: &mut [u8]) {
    let logos: Vec<&Raster> = LOGOS.iter().collect();
    cartouche_pipeline::render_error(layout, background, window, &logos, frame);
}

#[cfg(test)]
mod tests {
    use super::LOGOS;

    #[test]
    fn both_rasters_are_compiled_in_whole() {
        let sides: Vec<u32> = LOGOS.iter().map(|r| r.size.width()).collect();
        assert_eq!(sides, [256, 128]);
    }
}
