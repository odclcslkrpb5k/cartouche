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

/// The window's icon, as `_NET_WM_ICON` takes it: for each size, width, height, then ARGB
/// pixels (tools/gen-logo). The title bar, Alt-Tab and the taskbar show it; xfwm4 does not take
/// the icon from the desktop file (owner's test, M7).
pub(crate) fn window_icon() -> Vec<u32> {
    let bytes = include_bytes!("../assets/window-icon.argb");
    bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect()
}

/// The error frame for a `window`: the logo centred on `background`.
pub(crate) fn render(layout: PixelLayout, background: [u8; 3], window: Size, frame: &mut [u8]) {
    let logos: Vec<&Raster> = LOGOS.iter().collect();
    cartouche_pipeline::render_error(layout, background, window, &logos, frame);
}

#[cfg(test)]
mod tests {
    use super::LOGOS;

    #[test]
    fn the_window_icon_holds_four_whole_sizes() {
        let icon = super::window_icon();
        let mut sizes = Vec::new();
        let mut rest = &icon[..];
        while let [w, h, tail @ ..] = rest {
            let n = usize::try_from(*w * *h).unwrap();
            assert!(tail.len() >= n, "{w}x{h} cut short");
            assert!(tail[..n].iter().any(|p| p >> 24 == 255), "{w}x{h} has opaque pixels");
            sizes.push(*w);
            rest = &tail[n..];
        }
        assert_eq!(sizes, [16, 32, 48, 64]);
    }

    #[test]
    fn both_rasters_are_compiled_in_whole() {
        let sides: Vec<u32> = LOGOS.iter().map(|r| r.size.width()).collect();
        assert_eq!(sides, [256, 128]);
    }
}
