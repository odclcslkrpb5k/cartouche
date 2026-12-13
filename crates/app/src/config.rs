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
}

/// `checker`, `#rrggbb`, or an image path: absolute, or `~/` for the home directory.
fn transparency(value: &str) -> Option<Transparency> {
    if value == "checker" {
        return Some(Transparency::Checker);
    }
    if value.starts_with('#') {
        return colour(value).map(Transparency::Colour);
    }
    if let Some(rest) = value.strip_prefix("~/") {
        let home = std::env::var_os("HOME")?;
        return Some(Transparency::Image(PathBuf::from(home).join(rest)));
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(Transparency::Image(path))
}

/// Why the file was refused: the line, for the title (never the file's contents, DP-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfigError {
    pub(crate) line: usize,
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
    for (index, raw) in text.lines().enumerate() {
        let line = index.saturating_add(1);
        // Comments are whole lines: a colour value starts with `#` too, so a trailing comment
        // could not be told from it.
        let content = raw.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let (key, value) = content.split_once('=').ok_or(ConfigError { line })?;
        let value = value.trim();
        match key.trim() {
            "min_width" => config.min.width = side(value).map_err(|()| ConfigError { line })?,
            "min_height" => config.min.height = side(value).map_err(|()| ConfigError { line })?,
            "background" => config.background = colour(value).ok_or(ConfigError { line })?,
            "transparency" => {
                config.transparency = transparency(value).ok_or(ConfigError { line })?;
            }
            _ => return Err(ConfigError { line }),
        }
    }
    Ok(config)
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cartouche").join("config"))
}

/// The configuration, or the defaults and why the file was refused. A missing file is the
/// defaults, not an error.
pub(crate) fn load() -> (Config, Option<ConfigError>) {
    let Some(text) = path().and_then(|p| std::fs::read(p).ok()) else {
        return (Config::default(), None);
    };
    match std::str::from_utf8(&text).map_err(|_e| ConfigError { line: 0 }).and_then(parse) {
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
        assert_eq!(parse("transparency = tile.png"), Err(ConfigError { line: 1 }));
        assert_eq!(parse("transparency = #12"), Err(ConfigError { line: 1 }));
    }

    #[test]
    fn any_bad_line_refuses_the_whole_file() {
        assert_eq!(parse("min_width = 100\nmin_widht = 5\n"), Err(ConfigError { line: 2 }));
        assert_eq!(parse("background = red"), Err(ConfigError { line: 1 }));
        assert_eq!(parse("min_height = -3"), Err(ConfigError { line: 1 }));
        assert_eq!(parse("min_height = 99999"), Err(ConfigError { line: 1 }));
        assert_eq!(parse("just words"), Err(ConfigError { line: 1 }));
    }
}
