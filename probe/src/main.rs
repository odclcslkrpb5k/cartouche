//! The flicker gate's probe (docs/plan.md §6).
//!
//!     cartouche-probe oracle [--compositor] -- APP ARGS...
//!     cartouche-probe pixel  [--compositor] --expect REF.ppm [--close MEAN_MILLI] [--key KEYSYM [--ctrl] | --resize WxH | --drop URI] [--then REF2.ppm [--between REF.ppm] [--margin RRGGBB]] [--frames A.ppm,B.ppm,... [--timing MS,MS,...]] [--runs N] -- APP ARGS...
//!
//! `--close` judges a decoded image: every visible capture equal to the final one, and the final
//! one within that mean difference (thousandths per channel) of the reference.
//!
//! Exits 0 when every rule held, 1 when one broke (each printed), 2 on a usage or setup error.

mod manager;
mod oracle;
mod pixel;
mod requests;
mod screen;
mod xdnd;

use std::process::{Command, ExitCode};
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
use x11rb::wrapper::ConnectionExt as _;

/// Takes `_NET_WM_CM_Sn`, so the viewer sees a compositing manager (ICCCM selection ownership,
/// with a window of the probe's own as the owner).
pub(crate) fn own_cm_selection(
    conn: &impl Connection,
    screen: usize,
    root: u32,
) -> Result<(), String> {
    let owner = conn.generate_id().map_err(|e| e.to_string())?;
    conn.create_window(
        0,
        owner,
        root,
        -1,
        -1,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )
    .map_err(|e| e.to_string())?;
    let name = format!("_NET_WM_CM_S{screen}");
    let atom = conn
        .intern_atom(false, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom;
    conn.set_selection_owner(owner, atom, x11rb::CURRENT_TIME).map_err(|e| e.to_string())?;
    conn.sync().map_err(|e| e.to_string())?;
    Ok(())
}

struct Args {
    mode: String,
    compositor: bool,
    expect: Option<String>,
    close: Option<u64>,
    key: Option<u32>,
    resize: Option<(u16, u16)>,
    then: Option<String>,
    between: Option<String>,
    frames: Option<String>,
    timing: Vec<u32>,
    ctrl: bool,
    drop: Option<String>,
    margin: [u8; 3],
    runs: u32,
    app: Vec<String>,
}

fn parse(args: Vec<String>) -> Option<Args> {
    let mut it = args.into_iter();
    let mode = it.next()?;
    let mut a = Args {
        mode,
        compositor: false,
        expect: None,
        close: None,
        key: None,
        resize: None,
        then: None,
        between: None,
        frames: None,
        timing: Vec::new(),
        ctrl: false,
        drop: None,
        margin: [0, 0, 0],
        runs: 1,
        app: Vec::new(),
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--compositor" => a.compositor = true,
            "--expect" => a.expect = Some(it.next()?),
            "--runs" => a.runs = it.next()?.parse().ok()?,
            "--close" => a.close = Some(it.next()?.parse().ok()?),
            "--key" => {
                a.key = Some(u32::from_str_radix(it.next()?.trim_start_matches("0x"), 16).ok()?);
            }
            "--then" => a.then = Some(it.next()?),
            "--between" => a.between = Some(it.next()?),
            "--frames" => a.frames = Some(it.next()?),
            "--ctrl" => a.ctrl = true,
            "--drop" => a.drop = Some(it.next()?),
            "--timing" => {
                let list = it.next()?;
                a.timing = list.split(',').map(|d| d.parse().ok()).collect::<Option<Vec<u32>>>()?;
            }
            "--margin" => {
                let hex = u32::from_str_radix(it.next()?.trim_start_matches('#'), 16).ok()?;
                let [_, r, g, b] = hex.to_be_bytes();
                a.margin = [r, g, b];
            }
            "--resize" => {
                let (w, h) =
                    it.next()?.split_once('x').map(|(w, h)| (w.parse().ok(), h.parse().ok()))?;
                a.resize = Some((w?, h?));
            }
            "--" => {
                a.app = it.collect();
                break;
            }
            _ => return None,
        }
    }
    (!a.app.is_empty()).then_some(a)
}

#[expect(clippy::disallowed_methods, reason = "the probe's report is its stdout")]
fn report(line: &str) {
    use std::io::Write as _;
    if writeln!(std::io::stdout().lock(), "{line}").is_err() {}
}

/// `screen [--runs N] [--settle-ms N] --config 'NAME|CMD ARG...' ...`: layer 3 on the desktop.
fn screen_mode(args: &[String]) -> ExitCode {
    let mut runs = 10u32;
    let mut settle = Duration::from_millis(400);
    let mut configs = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let value = it.next();
        match (arg.as_str(), value) {
            ("--runs", Some(v)) => runs = v.parse().unwrap_or(runs),
            ("--settle-ms", Some(v)) => settle = Duration::from_millis(v.parse().unwrap_or(400)),
            ("--config", Some(v)) => {
                let Some((name, cmd)) = v.split_once('|') else { return ExitCode::from(2) };
                configs.push(screen::Config {
                    name: name.to_owned(),
                    cmd: cmd.split_whitespace().map(str::to_owned).collect(),
                });
            }
            _ => {
                report(
                    "usage: cartouche-probe screen [--runs N] [--settle-ms N] --config 'NAME|CMD ARGS' ...",
                );
                return ExitCode::from(2);
            }
        }
    }
    match screen::run(&configs, runs, settle, &report) {
        Ok(all) => {
            let mut flicker = false;
            for (config, results) in configs.iter().zip(&all) {
                let finals: Vec<u64> = results.iter().filter_map(|r| r.t_final).collect();
                let others: usize = results.iter().map(|r| r.other).sum();
                let lead = results.iter().map(screen::Run::title_lead).max().unwrap_or(0);
                flicker |= others > 0 || lead > 0;
                report(&format!(
                    "summary cfg={} n={} visible_ms(min/med/p90/max)={} flicker_captures={others} max_title_lead_us={lead}",
                    config.name,
                    results.len(),
                    screen::spread(finals),
                ));
            }
            if flicker { ExitCode::from(1) } else { ExitCode::SUCCESS }
        }
        Err(e) => {
            report(&format!("screen: error: {e}"));
            ExitCode::from(2)
        }
    }
}

/// The modes with arguments of their own: `screen` and `manager`.
fn other_mode(raw: &[String]) -> Option<ExitCode> {
    match raw.split_first().map(|(m, r)| (m.as_str(), r)) {
        Some(("screen", rest)) => Some(screen_mode(rest)),
        Some(("maximize", [window])) => Some(match maximize(window) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                report(&format!("maximize: {e}"));
                ExitCode::from(1)
            }
        }),
        Some(("manager", [out])) => {
            Some(match manager::run(std::path::Path::new(out), Duration::from_secs(20)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    report(&format!("manager: {e}"));
                    ExitCode::from(1)
                }
            })
        }
        _ => None,
    }
}

/// Asks the window manager to maximize `window` (a decimal or 0x id), as its maximize button
/// does: `_NET_WM_STATE` add, both axes (EWMH; this xdotool predates `windowstate`).
fn maximize(window: &str) -> Result<(), String> {
    use x11rb::protocol::xproto::{ClientMessageEvent, EventMask};
    let id = match window.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => window.parse(),
    }
    .map_err(|e| e.to_string())?;
    let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots.get(screen).ok_or("no screen")?.root;
    let atom = |name: &str| -> Result<u32, String> {
        Ok(conn
            .intern_atom(false, name.as_bytes())
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .atom)
    };
    let (state, vert, horz) = (
        atom("_NET_WM_STATE")?,
        atom("_NET_WM_STATE_MAXIMIZED_VERT")?,
        atom("_NET_WM_STATE_MAXIMIZED_HORZ")?,
    );
    // 1: add; source 1: a normal application.
    let message = ClientMessageEvent::new(32, id, state, [1, vert, horz, 1, 0]);
    let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
    conn.send_event(false, root, mask, message).map_err(|e| e.to_string())?;
    conn.flush().map_err(|e| e.to_string())
}

/// What every capture is held to: an animation's frames, a decoded image's close reference, or
/// an exact one.
fn expectation<'a>(
    args: &'a Args,
    frames: &'a [pixel::Rgb],
    reference: &'a pixel::Rgb,
) -> pixel::Expect<'a> {
    match args.close {
        _ if !frames.is_empty() => pixel::Expect::OneOf {
            frames,
            timing: (!args.timing.is_empty()).then_some(args.timing.as_slice()),
        },
        Some(max_mean_milli) => pixel::Expect::Close { reference, max_mean_milli },
        None => pixel::Expect::Exact(reference),
    }
}

/// The frames named, comma-separated, as PPMs.
fn read_frames(list: &str) -> Result<Vec<pixel::Rgb>, String> {
    list.split(',')
        .filter(|p| !p.is_empty())
        .map(|path| {
            std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| pixel::read_ppm(&b))
        })
        .collect()
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = other_mode(&raw) {
        return code;
    }
    let Some(args) = parse(raw) else {
        report(
            "usage: cartouche-probe oracle|pixel [--compositor] [--expect REF.ppm] [--runs N] -- APP...",
        );
        return ExitCode::from(2);
    };
    let path = if args.compositor { "compositor" } else { "no compositor" };
    let Some((program, app_args)) = args.app.split_first() else { return ExitCode::from(2) };
    let spawn = || Command::new(program).args(app_args).spawn();
    match args.mode.as_str() {
        "oracle" => match oracle::record(
            spawn,
            args.compositor,
            Duration::from_secs(5),
            Duration::from_millis(300),
        ) {
            Ok(v) => {
                report(&format!(
                    "oracle ({path}): {} requests, presented: {}",
                    v.requests, v.presented
                ));
                for m in &v.violations {
                    report(&format!("oracle ({path}): VIOLATION: {m}"));
                }
                if v.violations.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) }
            }
            Err(e) => {
                report(&format!("oracle ({path}): error: {e}"));
                ExitCode::from(2)
            }
        },
        "pixel" => {
            let Some(reference) = args.expect.as_deref().map(std::fs::read) else {
                report("pixel: --expect REF.ppm is required");
                return ExitCode::from(2);
            };
            let reference =
                match reference.map_err(|e| e.to_string()).and_then(|b| pixel::read_ppm(&b)) {
                    Ok(r) => r,
                    Err(e) => {
                        report(&format!("pixel: cannot read the reference: {e}"));
                        return ExitCode::from(2);
                    }
                };
            let step = match then_step(&args) {
                Ok(step) => step,
                Err(e) => {
                    report(&format!("pixel: {e}"));
                    return ExitCode::from(2);
                }
            };
            // The margin colour exposed areas show (--margin; the viewer's default is black).
            let then = step.as_ref().map(|(action, reference, between)| pixel::Then {
                action: *action,
                reference,
                between: between.as_ref(),
                margin: args.margin,
                drop: args.drop.as_deref(),
            });
            // An animation's frames (--frames A.ppm,B.ppm,...): each capture must be one of them.
            let frames = match read_frames(args.frames.as_deref().unwrap_or_default()) {
                Ok(f) => f,
                Err(e) => {
                    report(&format!("pixel: cannot read a frame: {e}"));
                    return ExitCode::from(2);
                }
            };
            let mut failed = false;
            for i in 0..args.runs {
                let expect = expectation(&args, &frames, &reference);
                match pixel::watch(spawn, args.compositor, expect, then, Duration::from_millis(300))
                {
                    Ok(run) => {
                        report(&format!(
                            "pixel ({path}) run {i}: {} captures, {} visible, reference shown: {}",
                            run.captures, run.visible, run.reached_reference
                        ));
                        for m in &run.violations {
                            report(&format!("pixel ({path}) run {i}: VIOLATION: {m}"));
                        }
                        failed |= !run.violations.is_empty();
                    }
                    Err(e) => {
                        report(&format!("pixel ({path}) run {i}: error: {e}"));
                        return ExitCode::from(2);
                    }
                }
            }
            if failed { ExitCode::from(1) } else { ExitCode::SUCCESS }
        }
        _ => ExitCode::from(2),
    }
}

/// The step after the first frame (`--key` or `--resize`, with `--then` and `--between`), with
/// its references read.
fn then_step(
    args: &Args,
) -> Result<Option<(pixel::Action, pixel::Rgb, Option<pixel::Rgb>)>, String> {
    let read = |path: &Option<String>, what: &str| -> Result<Option<pixel::Rgb>, String> {
        path.as_ref()
            .map(|p| std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| pixel::read_ppm(&b)))
            .transpose()
            .map_err(|e| format!("cannot read the {what} reference: {e}"))
    };
    let (after, between) = (read(&args.then, "--then")?, read(&args.between, "--between")?);
    let action = match (args.key, args.resize, &args.drop) {
        (Some(k), None, None) => Some(pixel::Action::Key(k, args.ctrl)),
        (None, Some((w, h)), None) => Some(pixel::Action::Resize(w, h)),
        (None, None, Some(_)) => Some(pixel::Action::Drop),
        (None, None, None) => None,
        _ => return Err("one of --key, --resize and --drop".into()),
    };
    match (action, after) {
        (Some(action), Some(reference)) => Ok(Some((action, reference, between))),
        (None, None) => Ok(None),
        _ => Err("--key or --resize goes with --then".into()),
    }
}
