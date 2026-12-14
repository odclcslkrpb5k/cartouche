//! The configuration file (docs/plan.md §4.9): `$XDG_CONFIG_HOME/cartouche/config`, `key = value`
//! lines and whole-line `#` comments, parsed all or nothing. A bad file is ignored as a whole and
//! reported, and the image still opens: a typo must not stop the viewer, and half a config is worse than
//! none.

use cartouche_pipeline::MinSize;
use std::path::PathBuf;

/// What shows through transparent pixels (owner, 2026-12-12).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Transparency {
    /// Black and white squares.
    #[default]
    Checker,
    Colour([u8; 3]),
    /// An image file, tiled.
    Image(PathBuf),
}

/// The defaults are the owner's (2026-12-12): a 128×128 floor, a black background around the
/// image, and a checkerboard behind transparency.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Config {
    pub(crate) min: MinSize,
    /// The margins around the image.
    pub(crate) background: [u8; 3],
    pub(crate) transparency: Transparency,
    /// The largest image `t` tiles (docs/plan.md §4.5).
    pub(crate) tile_max: TileMax,
}

/// `tile_max`: an image is tiled only when smaller than this on both axes. Default 1024×1024
/// (owner, 2026-12-13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TileMax {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Default for TileMax {
    fn default() -> Self {
        Self { width: 1024, height: 1024 }
    }
}

impl TileMax {
    /// Whether an image of this size may be tiled.
    pub(crate) fn admits(self, image: cartouche_format::Size) -> bool {
        image.width() < self.width && image.height() < self.height
    }
}

/// `WxH`, each side 1 to 16384.
fn tile_max(value: &str) -> Option<TileMax> {
    let (w, h) = value.split_once('x')?;
    let side = |v: &str| v.parse::<u32>().ok().filter(|v| (1..=16_384).contains(v));
    Some(TileMax { width: side(w)?, height: side(h)? })
}

/// `checker`, `#rrggbb`, or an image path: absolute, or `~/` for the home directory.
fn transparency(value: &str) -> Option<Transparency> {
    if value == "checker" {
        return Some(Transparency::Checker);
    }
    if value.starts_with('#') {
        return colour(value).map(Transparency::Colour);
    }
    // A path is checked once built: an empty or relative HOME would make `~/x` relative (M2
    // review). Its length is bounded so the decode helper's message always fits.
    let path = match value.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(value),
    };
    (path.is_absolute() && path.as_os_str().len() <= MAX_PATH).then_some(Transparency::Image(path))
}

/// The longest transparency image path accepted: `PATH_MAX`.
const MAX_PATH: usize = 4096;

/// Why the file was refused, for the title (never the file's contents, DP-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigError {
    /// A line that is not a known `key = value`.
    Line(usize),
    /// The file exists but cannot be read (M2 review: this fell back to the defaults silently).
    Unreadable,
    /// The file is not UTF-8 (M2 review: this was reported as "line 0").
    NotUtf8,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Line(line) => write!(f, "line {line}"),
            Self::Unreadable => f.write_str("cannot be read"),
            Self::NotUtf8 => f.write_str("not UTF-8 text"),
        }
    }
}

/// A side in pixels, or blank for no floor (`Ok(None)`); at most 16 384.
fn side(value: &str) -> Result<Option<u32>, ()> {
    if value.is_empty() {
        return Ok(None);
    }
    let v: u32 = value.parse().map_err(|_e| ())?;
    if v <= 16_384 { Ok(Some(v)) } else { Err(()) }
}

/// `#rrggbb`.
fn colour(value: &str) -> Option<[u8; 3]> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok());
    Some([byte(0)?, byte(2)?, byte(4)?])
}

pub(crate) fn parse(text: &str) -> Result<Config, ConfigError> {
    let mut config = Config::default();
    // A byte-order mark is not part of the first key (M2 review: it made line 1 fail).
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, raw) in text.lines().enumerate() {
        let line = index.saturating_add(1);
        // Comments are whole lines: a colour value starts with `#` too, so a trailing comment
        // could not be told from it.
        let content = raw.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let (key, value) = content.split_once('=').ok_or(ConfigError::Line(line))?;
        let value = value.trim();
        match key.trim() {
            "min_width" => config.min.width = side(value).map_err(|()| ConfigError::Line(line))?,
            "min_height" => {
                config.min.height = side(value).map_err(|()| ConfigError::Line(line))?;
            }
            "background" => config.background = colour(value).ok_or(ConfigError::Line(line))?,
            "tile_max" => config.tile_max = tile_max(value).ok_or(ConfigError::Line(line))?,
            "transparency" => {
                config.transparency = transparency(value).ok_or(ConfigError::Line(line))?;
            }
            _ => return Err(ConfigError::Line(line)),
        }
    }
    Ok(config)
}

fn path() -> Option<PathBuf> {
    path_from(std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"))
}

/// The config file's path from `XDG_CONFIG_HOME` and `HOME` (pure, for the tests).
fn path_from(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let base = xdg
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cartouche").join("config"))
}

/// The configuration, or the defaults and why the file was refused. A missing file is the
/// defaults, not an error.
pub(crate) fn load() -> (Config, Option<ConfigError>) {
    path().map_or((Config::default(), None), |p| load_from(&p))
}

/// The configuration in `path`; see [`load`].
fn load_from(path: &std::path::Path) -> (Config, Option<ConfigError>) {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Config::default(), None),
        Err(_e) => return (Config::default(), Some(ConfigError::Unreadable)),
    };
    match std::str::from_utf8(&text).map_err(|_e| ConfigError::NotUtf8).and_then(parse) {
        Ok(config) => (config, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, ConfigError, parse};
    use cartouche_pipeline::MinSize;

    #[test]
    fn an_empty_file_is_the_defaults() {
        assert_eq!(parse(""), Ok(Config::default()));
        assert_eq!(parse("# just a comment\n\n"), Ok(Config::default()));
    }

    #[test]
    fn every_key_and_a_blank_floor() {
        let c = parse("# a comment line\nmin_width = 100\nmin_height =\nbackground = #1a2B3c\n")
            .unwrap();
        assert_eq!(c.min, MinSize { width: Some(100), height: None });
        assert_eq!(c.background, [0x1a, 0x2b, 0x3c]);
    }

    #[test]
    fn transparency_values() {
        use super::Transparency;
        assert_eq!(parse("transparency = checker").unwrap().transparency, Transparency::Checker);
        assert_eq!(
            parse("transparency = #808080").unwrap().transparency,
            Transparency::Colour([128, 128, 128])
        );
        assert_eq!(
            parse("transparency = /usr/share/backgrounds/tile.png").unwrap().transparency,
            Transparency::Image("/usr/share/backgrounds/tile.png".into())
        );
        assert!(matches!(
            parse("transparency = ~/tile.png").unwrap().transparency,
            Transparency::Image(p) if p.ends_with("tile.png") && p.is_absolute()
        ));
        // A relative path is ambiguous (relative to what?), and refused.
        assert_eq!(parse("transparency = tile.png"), Err(ConfigError::Line(1)));
        assert_eq!(parse("transparency = #12"), Err(ConfigError::Line(1)));
    }

    #[test]
    fn tile_max_is_two_sides_and_admits_only_smaller_images() {
        use super::TileMax;
        use cartouche_format::Size;
        let default = Config::default().tile_max;
        assert_eq!(default, TileMax { width: 1024, height: 1024 });
        assert!(default.admits(Size::new(1023, 1023).unwrap()));
        assert!(!default.admits(Size::new(1024, 10).unwrap()), "smaller on both axes");
        assert!(!default.admits(Size::new(10, 1024).unwrap()));
        assert_eq!(
            parse("tile_max = 300x200").unwrap().tile_max,
            TileMax { width: 300, height: 200 }
        );
        for bad in ["300", "0x5", "5x", "x5", "20000x5", "3 x 4"] {
            assert_eq!(parse(&format!("tile_max = {bad}")), Err(ConfigError::Line(1)), "{bad}");
        }
    }

    #[test]
    fn any_bad_line_refuses_the_whole_file() {
        assert_eq!(parse("min_width = 100\nmin_widht = 5\n"), Err(ConfigError::Line(2)));
        assert_eq!(parse("background = red"), Err(ConfigError::Line(1)));
        assert_eq!(parse("min_height = -3"), Err(ConfigError::Line(1)));
        assert_eq!(parse("min_height = 99999"), Err(ConfigError::Line(1)));
        assert_eq!(parse("just words"), Err(ConfigError::Line(1)));
    }
}

#[cfg(test)]
mod review_tests {
    use super::{ConfigError, Transparency, parse};

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_first_key() {
        assert!(parse("\u{feff}min_width = 10\n").is_ok());
    }

    #[test]
    fn an_overlong_path_is_refused_so_the_helper_message_always_fits() {
        let long = format!("transparency = /{}", "a".repeat(5000));
        assert_eq!(parse(&long), Err(ConfigError::Line(1)));
        assert_eq!(
            parse("transparency = /tiles/a.png").unwrap().transparency,
            Transparency::Image("/tiles/a.png".into())
        );
    }

    #[test]
    fn errors_name_the_line_or_the_reason() {
        assert_eq!(ConfigError::Line(3).to_string(), "line 3");
        assert_eq!(ConfigError::Unreadable.to_string(), "cannot be read");
        assert_eq!(ConfigError::NotUtf8.to_string(), "not UTF-8 text");
    }
}

#[cfg(test)]
mod file_tests {
    use super::{ConfigError, load_from, parse, path_from};
    use std::path::Path;

    #[test]
    fn the_path_follows_xdg_then_home() {
        let p = |x: Option<&str>, h: Option<&str>| path_from(x.map(Into::into), h.map(Into::into));
        assert_eq!(p(Some("/x"), Some("/h")).unwrap(), Path::new("/x/cartouche/config"));
        assert_eq!(p(Some(""), Some("/h")).unwrap(), Path::new("/h/.config/cartouche/config"));
        assert_eq!(p(None, Some("/h")).unwrap(), Path::new("/h/.config/cartouche/config"));
        assert_eq!(p(None, None), None);
    }

    #[test]
    fn a_missing_file_is_the_defaults_and_an_unreadable_one_is_named() {
        assert_eq!(load_from(Path::new("/nonexistent/cartouche/config")).1, None);
        // A folder where the file should be: it exists but cannot be read as a file.
        assert_eq!(load_from(Path::new("/")).1, Some(ConfigError::Unreadable));
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/main.rs");
        assert!(matches!(load_from(&here).1, Some(ConfigError::Line(_))), "Rust is no config");
    }

    #[test]
    fn a_colour_is_six_hex_digits_exactly() {
        assert!(parse("background = #12345g").is_err(), "six characters, one not hex");
        assert!(parse("background = #1234567").is_err());
        assert!(parse("background = #abcdef").is_ok());
    }
}
