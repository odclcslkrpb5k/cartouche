//! The one sanctioned path to stdout and stderr (docs/plan.md §7, DP-3). Messages name kinds and
//! codes, never paths or values from a file: users paste stderr into public bug reports.
#![expect(clippy::disallowed_methods, reason = "this module is the sanctioned output path")]

use std::io::Write as _;

/// A line on stdout (`--help`, `--version`).
pub(crate) fn out(line: &str) -> std::io::Result<()> {
    writeln!(std::io::stdout().lock(), "{line}")
}

/// A line on stderr, prefixed with the program's name.
pub(crate) fn err(line: &str) -> std::io::Result<()> {
    writeln!(std::io::stderr().lock(), "cartouche: {line}")
}
