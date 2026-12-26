# Cartouche — agent instructions

A fast, flicker-free image viewer for Linux (X11). Rust, no GUI toolkit (x11rb).
The plan is [`docs/plan.md`](docs/plan.md). Durable agent context goes in `docs/claude-notes.md`
(gitignored); read it at the start of every session once it exists.

## Goals, in order

1. Opening speed: exec to first on-screen frame with the image correct.
2. No flicker or jank: present only complete, correctly sized, correctly oriented frames.
3. Minimal UI: the window is the image; state goes in the title.

## House standard

[Paranoid TypeScript](https://github.com/odclcslkrpb5k/paranoid-typescript), core plus the
[Paranoid Rust appendix](https://github.com/odclcslkrpb5k/paranoid-typescript/blob/2f925ff0997968fb251b430bdbba0f41ed371e76/appendices/rust.md).
Last read at `2f925ff0997968fb251b430bdbba0f41ed371e76`. The standard is maintained elsewhere;
send it proposals, never edit it.

Every fix, control and action item names its rung on the Hierarchy of Defect Controls
(Eliminate, Substitute, Engineer, Administer, Protect).

## Deviations (RP-6)

- **RP-3:** the notes file `docs/claude-notes.md` is gitignored, as in Quoin and Chandler. Context
  that matters to others goes in docs/plan.md or commit messages.
- **RP-7:** a Cargo workspace under `crates/`, not `src/`, as in Galley and Jackstay.
- **`spikes/`** is M0 measurement code, exempt from the standard and excluded from the workspace.
  It is deleted at the start of M1 behind the tag `m0-spike` (plan §3).
- **Phone-video calibration** of compositing to photon is Administer, chosen deliberately: xfwm4
  gives no frame-timing feedback (plan §6).
- **No CI (TC-5, TC-10's daily advisory run):** owner's choice, 2026-12-12. The gate runs
  locally, and a pre-push hook refuses a push without a gate stamp for that tree (Galley-style).
  Advisories are checked at every gate run, not daily.

Licence: MIT.

## Commands

- `./check`: the gate. It runs every check in the pinned container and stamps the tree when it
  is clean. The pre-push hook refuses a push whose tree has no stamp.
- `tools/build-release`: the one way to build the release binary: with every build option on, HEIC
  too (`--features heic` of `cartouche`, off by default: patents; owner, 2026-12-25). Any cargo command
  you run on the workspace wants `--all-features`. `tools/without-options` (a gate step) holds that a
  plain build has no HEVC in it.
- `./dev CMD`: run anything in the pinned container (TC-9).
- `./dev tools/quick`: the iteration loop. It **formats first**, then runs clippy and the tests.
  Use it after every Rust edit: hand-written code failed the gate's format step twice in M1.
- `./dev prove-checks [plant...]`: plants one bug per control (`tools/plants.txt` and `.sh`) in a
  copy of the tree, and asserts the gate fails at that control's step for that reason. Add a
  plant with every new control. `--applies-only` (a gate step) checks only that every plant still
  changes the code; the full run is part of each milestone's definition of done, since a plant
  can still apply and yet no longer be caught. It wants about 13 GB of disk.
- `./dev panic-sites [--record]`: the reviewed panic inventory, `docs/panic-sites.txt`. `--record` marks
  each new line `unreviewed: `: remove the panic, or read the line and then take the mark away.
- `./dev rust-checks test-floor --record --all-features`: run it after adding tests. The gate wants each test
  binary's count to be exactly the one in `tools/test-floor.txt`. It also runs rust-checks for
  hidden characters, constants and lints.
- These three tools are the standard's own, pinned in the Dockerfile. Before moving the
  hash, review what changed and write it up in `docs/tool-reviews.md` (AD-7; a gate step). Send
  flaws there, never patch them here.
- `./dev tools/xtest [RUNS]`: the flicker gate alone, under Xvfb with xfwm4. It runs the
  probe's RECORD oracle and pixel probe on both startup paths (a gate step).
- `.cache/probe-target/release/cartouche-probe screen --runs N --config 'NAME|CMD ARGS' ...`:
  layer 3, run on the real desktop. It times the real viewer from exec to the correct image on
  screen, and reports flicker and title-bar lead. Make the bench images with
  `./dev tools/gen-bench-fixtures` (into `.cache/bench`). It flashes windows: say so first, and
  ask for an idle machine for baselines.
- `tools/desktop-bench pack | check HOST | run HOST [RUNS]`: layer 3 on a desktop that is another
  machine (`flapper.local`), over ssh, from a temporary folder there (on the host, after `./check`).
  `run` covers that screen for minutes: say so first and wait for the owner's go. `check` opens no
  window.
- `./dev tools/fuzz SECONDS [TARGET...]`: fuzzes for SECONDS a target (cargo-fuzz, pinned
  nightly). One target: `decode`, every format through the registry (paranoid-codecs fuzzes each
  decoder alone). New inputs go to `.cache/fuzz-corpus/TARGET`, crashes to
  `.cache/fuzz-artifacts`; `fuzz/corpus/decode` seeds it. Not in the gate; part of each
  milestone's definition of done.
- `./dev tools/mutants [--since REF] [FILE...]`: cargo-mutants on the core files, crate by
  crate, each crate's mutants tested only by the suites that cover it; `--since REF` mutates
  only the lines changed since REF (a milestone passes the commit it started from). Results in
  `.cache/mutants/{missed,timeout}.txt`. Always use this wrapper: a shared `CARGO_TARGET_DIR`
  made a whole run meaningless. Not in the gate; part of each milestone's definition of done.
- `tools/install [--prefix DIR] [--uninstall]`: install this checkout's release build into
  `~/.local` through `install.sh` (on the host, after `./check`).
- `tools/publish`: release the gate's build of HEAD on GitHub (on the host; outward-facing, so
  only when the owner asks). `install.sh` installs the latest release.
- `tools/wait-for SECONDS CMD`: the only way to poll. The Claude hook refuses loops that sleep
  without a deadline.
- The commit hooks refuse a commit that names a private project or machine (`agora guard`): reword it. A line that
  has such a name already is refused too when it is edited.
- The Claude push guard matches command *text*. A shell command that only mentions the
  bypass flags is refused too, so edit such text with the Edit tool.
