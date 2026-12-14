//! Cartouche, a small, fast, flicker-free image viewer (docs/plan.md).

mod args;
mod config;
mod decode;
mod folder;
mod helper;
mod keys;
mod logo;
mod output;
mod title;
mod view;
mod zoom;

use std::process::ExitCode;

/// The commit the release was built from (`CARTOUCHE_VERSION`, set by the gate), else `dev`.
const VERSION: &str = match option_env!("CARTOUCHE_VERSION") {
    Some(v) if !v.is_empty() => v,
    Some(_) | None => "dev",
};

const HELP: &str = "\
usage: cartouche FILE
       cartouche --from-clipboard
       cartouche --pattern=WIDTHxHEIGHT   a generated test image (the gate's display tests)

Shows a JPEG or PNG image (more formats arrive in M3, the rest of a folder in M5).
Keys: q, w, Ctrl+Q or Ctrl+W close the window.

Configuration, all optional: ~/.config/cartouche/config
  min_width = 128        smallest window width in pixels; blank for none
  min_height = 128       smallest window height; blank for none
  background = #000000   colour of the margins around the image
  transparency = checker behind transparent pixels: checker (black and white squares),
                         #rrggbb, or an image file to tile (an absolute path or ~/...)";

fn run(source: decode::Source, files: Vec<std::path::PathBuf>) -> std::io::Result<ExitCode> {
    let (config, config_error) = config::load();
    match view::show(source, files, config, config_error) {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => output::err(&e.to_string()).map(|()| ExitCode::FAILURE),
    }
}

fn main() -> ExitCode {
    // Location only: a panic's message may quote file contents or paths (DP-3, ER-5).
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map_or_else(
            || "unknown location".to_owned(),
            |l| format!("{}:{}", l.file(), l.line()),
        );
        // Nothing more can be done if stderr is gone.
        if output::err(&format!("internal error at {place}")).is_err() {}
    }));
    // The decode helper (docs/plan.md §7): this binary, started again by the viewer. Internal,
    // so it is not in --help.
    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some((first, rest)) = argv.split_first()
        && first == "--decode-helper"
    {
        return helper::main(rest);
    }
    let printed = match args::parse(argv) {
        Ok(args::Command::Help) => output::out(HELP).map(|()| ExitCode::SUCCESS),
        Ok(args::Command::Version) => {
            output::out(&format!("cartouche {VERSION}")).map(|()| ExitCode::SUCCESS)
        }
        Ok(args::Command::Pattern(size)) => run(decode::Source::Pattern(size), Vec::new()),
        // The first file is opened; Left/Right visit the others given, or its folder (§4.5).
        Ok(args::Command::Open(files)) => match files.first() {
            Some(first) => run(
                decode::Source::File(first.into()),
                files.iter().map(std::path::PathBuf::from).collect(),
            ),
            None => output::err("nothing to show; see --help").map(|()| ExitCode::from(2)),
        },
        Ok(args::Command::FromClipboard) => {
            output::err("--from-clipboard arrives in milestone M8").map(|()| ExitCode::from(2))
        }
        Err(e) => output::err(&match e {
            args::ArgError::UnknownOption(o) => format!("unknown option {o}; see --help"),
            args::ArgError::NothingToShow => "nothing to show; see --help".to_owned(),
            args::ArgError::ClipboardAndFiles => {
                "--from-clipboard takes no files; see --help".to_owned()
            }
            args::ArgError::BadPattern(v) => format!("--pattern needs WIDTHxHEIGHT, not {v}"),
        })
        .map(|()| ExitCode::from(2)),
    };
    printed.unwrap_or(ExitCode::from(74)) // EX_IOERR: stdout or stderr is gone
}
