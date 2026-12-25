//! The command line, parsed once into a [`Command`] (BD-1).

use cartouche_format::Size;
use std::ffi::OsString;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Help,
    Version,
    /// The types of image this build opens, for the desktop file (install.sh).
    MimeTypes,
    /// Show the clipboard's image (docs/plan.md §4.8, M8).
    FromClipboard,
    /// Show a generated test image of this size (the gate's display tests, docs/plan.md §6).
    Pattern(Size),
    /// Show these files; a file name is bytes, never assumed UTF-8.
    Open(Vec<OsString>),
    /// No file at all.
    Nothing,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ArgError {
    UnknownOption(String),
    /// `--from-clipboard` together with files.
    ClipboardAndFiles,
    /// `--pattern=` without a valid `WIDTHxHEIGHT`.
    BadPattern(String),
}

fn parse_size(text: &str) -> Option<Size> {
    let (w, h) = text.split_once('x')?;
    Size::new(w.parse().ok()?, h.parse().ok()?)
}

pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, ArgError> {
    let mut files = Vec::new();
    let mut from_clipboard = false;
    let mut options_done = false;
    for arg in args {
        if options_done {
            files.push(arg);
            continue;
        }
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--version") => return Ok(Command::Version),
            Some("--mime-types") => return Ok(Command::MimeTypes),
            Some("--from-clipboard") => from_clipboard = true,
            Some("--") => options_done = true,
            Some(option) if option.starts_with("--pattern=") => {
                let value = option.trim_start_matches("--pattern=");
                return parse_size(value)
                    .map(Command::Pattern)
                    .ok_or_else(|| ArgError::BadPattern(value.to_owned()));
            }
            Some(option) if option.starts_with('-') && option != "-" => {
                return Err(ArgError::UnknownOption(option.to_owned()));
            }
            Some(_) | None => files.push(arg),
        }
    }
    match (from_clipboard, files.is_empty()) {
        (true, true) => Ok(Command::FromClipboard),
        (true, false) => Err(ArgError::ClipboardAndFiles),
        // No file: the window opens on the logo (owner, M7), as from a launcher.
        (false, true) => Ok(Command::Nothing),
        (false, false) => Ok(Command::Open(files)),
    }
}

#[cfg(test)]
mod tests {
    use super::{ArgError, Command, parse};
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    fn run(args: &[&str]) -> Result<Command, ArgError> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn files_options_and_errors() {
        assert_eq!(run(&["--help"]), Ok(Command::Help));
        assert_eq!(run(&["a.jpg", "--version"]), Ok(Command::Version));
        assert_eq!(run(&["--mime-types"]), Ok(Command::MimeTypes));
        assert_eq!(run(&["--from-clipboard"]), Ok(Command::FromClipboard));
        assert_eq!(run(&["--from-clipboard", "a.jpg"]), Err(ArgError::ClipboardAndFiles));
        assert_eq!(run(&[]), Ok(Command::Nothing), "no file opens the window on the logo");
        assert_eq!(run(&["--frobnicate"]), Err(ArgError::UnknownOption("--frobnicate".into())));
        assert_eq!(
            run(&["a.jpg", "b.png"]),
            Ok(Command::Open(vec!["a.jpg".into(), "b.png".into()]))
        );
    }

    #[test]
    fn pattern_sizes() {
        let size = cartouche_format::Size::new(640, 480).unwrap();
        assert_eq!(run(&["--pattern=640x480"]), Ok(Command::Pattern(size)));
        assert_eq!(run(&["--pattern=0x480"]), Err(ArgError::BadPattern("0x480".into())));
        assert_eq!(run(&["--pattern=big"]), Err(ArgError::BadPattern("big".into())));
    }

    #[test]
    fn a_double_dash_ends_options() {
        assert_eq!(run(&["--", "--help"]), Ok(Command::Open(vec!["--help".into()])));
    }

    #[test]
    fn non_utf8_file_names_are_kept_as_bytes() {
        let name = OsString::from_vec(vec![b'c', b'a', b'f', 0xe9, b'.', b'j', b'p', b'g']);
        assert_eq!(parse([name.clone()]), Ok(Command::Open(vec![name])));
    }
}
