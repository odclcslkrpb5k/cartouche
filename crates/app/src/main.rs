//! Cartouche, a small, fast, flicker-free image viewer (docs/plan.md).

mod args;
mod output;
mod view;

use std::process::ExitCode;

/// The commit the release was built from (`CARTOUCHE_VERSION`, set by the gate), else `dev`.
const VERSION: &str = match option_env!("CARTOUCHE_VERSION") {
    Some(v) if !v.is_empty() => v,
    Some(_) | None => "dev",
};

const HELP: &str = "\
usage: cartouche FILE...
       cartouche --from-clipboard
       cartouche --pattern=WIDTHxHEIGHT   a generated test image (the gate's display tests)

Shows images. Keys: q, w, Ctrl+Q or Ctrl+W close the window; Escape leaves fullscreen.
(Viewing arrives in milestone M2; see docs/plan.md.)";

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
    let printed = match args::parse(std::env::args_os().skip(1)) {
        Ok(args::Command::Help) => output::out(HELP).map(|()| ExitCode::SUCCESS),
        Ok(args::Command::Version) => {
            output::out(&format!("cartouche {VERSION}")).map(|()| ExitCode::SUCCESS)
        }
        Ok(args::Command::Pattern(size)) => match view::show_pattern(size) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            Err(e) => output::err(&e.to_string()).map(|()| ExitCode::FAILURE),
        },
        Ok(args::Command::Open(_) | args::Command::FromClipboard) => {
            output::err("viewing is not built yet (milestone M2)").map(|()| ExitCode::from(2))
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
