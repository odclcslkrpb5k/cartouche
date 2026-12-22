//! Layer 3 of the flicker gate, and the first-frame timer (docs/plan.md §6): run on the real
//! desktop, against the real window manager and compositor. A report, not a gate.
//!
//! A magenta backdrop covers the screen (raised and activated before each run). Each run spawns
//! the viewer with `CARTOUCHE_TIMELINE_T0` (a `CLOCK_MONOTONIC` time taken just before the spawn),
//! finds its window, and grabs strips of the client area and one strip through the title bar from
//! the root window (which, under a compositor, holds what is on screen), inside a server grab so
//! each capture is one moment. Captures are classified against the final one:
//!   backdrop: at least 98% magenta (not visible yet);
//!   final:    at most 0.5% of pixels more than 8 per channel from the final capture;
//!   other:    anything else visible: flicker.
//! A title bar visible before the content is flicker too (M0b: xfwm4 draws an undrawn window's
//! frame). Configurations are interleaved run by run.

use crate::pixel::{find_window, s};
use std::io::Read as _;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux,
    EventMask, ImageFormat, PropMode, StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// How much of the window one grab reads: 9 strips of 2 rows, spread from its top edge to its
/// bottom. Whole frames would be slow to fetch, and the time between grabs is the resolution of
/// every time reported here; strips over the full height still tell a frame in part from a whole one.
const STRIPS: u16 = 9;
const STRIP_ROWS: u16 = 2;

/// Magenta in the root's BGRX bytes.
const MAGENTA: [u8; 3] = [0xff, 0x00, 0xff];

/// One configuration: a name and the command to launch.
#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
    pub cmd: Vec<String>,
}

/// One run's findings, in microseconds since t0.
#[derive(Debug, Default, Clone)]
pub struct Run {
    pub t_map: u64,
    pub t_visible: Option<u64>,
    pub t_final: Option<u64>,
    pub t_title: Option<u64>,
    pub other: usize,
    pub grabs: usize,
    pub timeline: String,
}

impl Run {
    /// How long the title bar was visible before the content (flicker when above 0).
    #[must_use]
    pub fn title_lead(&self) -> u64 {
        match (self.t_title, self.t_final) {
            (Some(t), Some(f)) => f.saturating_sub(t),
            _ => 0,
        }
    }
}

struct Capture {
    t_us: u64,
    title_magenta: bool,
    px: Vec<u8>,
}

fn now_ns() -> u128 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u128::try_from(t.tv_sec).unwrap_or(0) * 1_000_000_000 + u128::try_from(t.tv_nsec).unwrap_or(0)
}

fn magenta_fraction(px: &[u8]) -> f64 {
    let (pixels, _) = px.as_chunks::<4>();
    let near = |a: u8, b: u8| a.abs_diff(b) <= 8;
    let m = pixels
        .iter()
        .filter(|p| near(p[0], MAGENTA[0]) && near(p[1], MAGENTA[1]) && near(p[2], MAGENTA[2]))
        .count();
    #[expect(clippy::cast_precision_loss, reason = "a fraction of at most a few million pixels")]
    let f = m as f64 / pixels.len().max(1) as f64;
    f
}

fn differ_fraction(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() {
        return 1.0;
    }
    let (pa, _) = a.as_chunks::<4>();
    let (pb, _) = b.as_chunks::<4>();
    let d = pa
        .iter()
        .zip(pb)
        .filter(|(p, q)| p.iter().zip(q.iter()).take(3).any(|(x, y)| x.abs_diff(*y) > 8))
        .count();
    #[expect(clippy::cast_precision_loss, reason = "a fraction of at most a few million pixels")]
    let f = d as f64 / pa.len().max(1) as f64;
    f
}

/// The backdrop: an undecorated, screen-sized magenta window.
fn backdrop(conn: &RustConnection, screen: usize) -> Result<u32, String> {
    let s0 = conn.setup().roots.get(screen).ok_or("no screen")?;
    let (root, w, h, depth, visual) =
        (s0.root, s0.width_in_pixels, s0.height_in_pixels, s0.root_depth, s0.root_visual);
    let win = conn.generate_id().map_err(s)?;
    conn.create_window(
        depth,
        win,
        root,
        0,
        0,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &CreateWindowAux::new().background_pixel(0x00ff_00ff),
    )
    .map_err(s)?;
    let motif = conn.intern_atom(false, b"_MOTIF_WM_HINTS").map_err(s)?.reply().map_err(s)?.atom;
    conn.change_property32(PropMode::REPLACE, win, motif, motif, &[2, 0, 0, 0, 0]).map_err(s)?;
    conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"probe-backdrop",
    )
    .map_err(s)?;
    conn.map_window(win).map_err(s)?;
    conn.flush().map_err(s)?;
    std::thread::sleep(Duration::from_millis(600));
    Ok(win)
}

fn raise(conn: &RustConnection, root: u32, win: u32, active: u32) -> Result<(), String> {
    let ev = ClientMessageEvent::new(32, win, active, [2u32, 0, 0, 0, 0]);
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
        ev,
    )
    .map_err(s)?;
    conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
        .map_err(s)?;
    conn.flush().map_err(s)?;
    std::thread::sleep(Duration::from_millis(300));
    while conn.poll_for_event().map_err(s)?.is_some() {}
    Ok(())
}

/// x, y, width, height in root coordinates.
type Rect = (i16, i16, u16, u16);
/// x, y and width of a one-row strip through the title bar.
type TitleStrip = (i16, i16, u16);

/// Client rectangle in root coordinates, and the title strip's row and span.
fn rects(
    conn: &RustConnection,
    root: u32,
    frame: u32,
    client: u32,
) -> Result<(Rect, TitleStrip), String> {
    let g = conn.get_geometry(client).map_err(s)?.reply().map_err(s)?;
    let at = conn.translate_coordinates(client, root, 0, 0).map_err(s)?.reply().map_err(s)?;
    let fg = conn.get_geometry(frame).map_err(s)?.reply().map_err(s)?;
    let title_y = if at.dst_y > fg.y.saturating_add(4) {
        fg.y.saturating_add(at.dst_y.saturating_sub(fg.y) / 2)
    } else {
        fg.y
    };
    Ok(((at.dst_x, at.dst_y, g.width, g.height), (fg.x, title_y, fg.width.max(1))))
}

fn grab(
    conn: &RustConnection,
    root: u32,
    client: (i16, i16, u16, u16),
    title: (i16, i16, u16),
) -> Result<(Vec<u8>, bool), String> {
    let (x, y, w, h) = client;
    conn.grab_server().map_err(s)?;
    let mut cookies = Vec::new();
    for k in 0..STRIPS {
        let span = h.saturating_sub(STRIP_ROWS);
        let dy = i16::try_from(u32::from(span) * u32::from(k) / u32::from(STRIPS - 1)).unwrap_or(0);
        cookies.push(
            conn.get_image(ImageFormat::Z_PIXMAP, root, x, y.saturating_add(dy), w, STRIP_ROWS, !0)
                .map_err(s)?,
        );
    }
    let title_cookie =
        conn.get_image(ImageFormat::Z_PIXMAP, root, title.0, title.1, title.2, 1, !0).map_err(s)?;
    conn.ungrab_server().map_err(s)?;
    let mut px = Vec::new();
    for c in cookies {
        px.extend_from_slice(&c.reply().map_err(s)?.data);
    }
    let title_magenta = title_cookie.reply().map_or(true, |r| magenta_fraction(&r.data) >= 0.5);
    Ok((px, title_magenta))
}

fn run_once(
    conn: &RustConnection,
    root: u32,
    pid_atom: u32,
    cmd: &[String],
    settle: Duration,
) -> Result<Run, String> {
    let (program, args) = cmd.split_first().ok_or("empty command")?;
    let t0 = now_ns();
    let mut child: Child = Command::new(program)
        .args(args)
        .env("CARTOUCHE_TIMELINE_T0", t0.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(s)?;
    let us = || u64::try_from(now_ns().saturating_sub(t0) / 1000).unwrap_or(u64::MAX);
    let start = std::time::Instant::now();
    let found = find_window(conn, root, pid_atom, child.id(), start + Duration::from_secs(5))?;
    let Some((frame, client)) = found else {
        child.kill().map_err(s)?;
        return Err("the viewer's window never appeared".into());
    };
    let mut run = Run { t_map: us(), ..Run::default() };
    let (client_rect, title_rect) = rects(conn, root, frame, client)?;
    let mut captures: Vec<Capture> = Vec::new();
    let mut final_seen_at: Option<std::time::Instant> = None;
    loop {
        let (px, title_magenta) = grab(conn, root, client_rect, title_rect)?;
        let t_us = us();
        let visible = magenta_fraction(&px) < 0.98;
        if visible && final_seen_at.is_none() {
            // Settle from the first visible capture: long enough for any later change to show.
            final_seen_at = Some(std::time::Instant::now());
        }
        captures.push(Capture { t_us, title_magenta, px });
        if final_seen_at.is_some_and(|t| t.elapsed() >= settle)
            || start.elapsed() > Duration::from_secs(8)
        {
            break;
        }
    }
    child.kill().map_err(s)?;
    child.wait().map_err(s)?;
    if let Some(mut out) = child.stdout.take() {
        let mut text = String::new();
        if out.read_to_string(&mut text).is_ok() {
            text.trim().clone_into(&mut run.timeline);
        }
    }
    run.grabs = captures.len();
    let Some(final_px) = captures.last().map(|c| c.px.clone()) else { return Ok(run) };
    run.t_title = captures.iter().find(|c| !c.title_magenta).map(|c| c.t_us);
    let mut visible_yet = false;
    for c in &captures {
        let backdrop = magenta_fraction(&c.px) >= 0.98;
        let is_final = !backdrop && differ_fraction(&c.px, &final_px) <= 0.005;
        if !backdrop && !visible_yet {
            visible_yet = true;
            run.t_visible = Some(c.t_us);
        }
        if is_final && run.t_final.is_none() {
            run.t_final = Some(c.t_us);
        }
        if visible_yet && !is_final {
            run.other += 1;
        }
    }
    Ok(run)
}

/// Runs every configuration `runs` times, interleaved.
///
/// # Errors
/// No X server, or a run's window never appears.
pub fn run(
    configs: &[Config],
    runs: u32,
    settle: Duration,
    report: &dyn Fn(&str),
) -> Result<Vec<Vec<Run>>, String> {
    let (conn, screen) = x11rb::connect(None).map_err(s)?;
    let root = conn.setup().roots.get(screen).ok_or("no screen")?.root;
    let pid_atom = conn.intern_atom(false, b"_NET_WM_PID").map_err(s)?.reply().map_err(s)?.atom;
    let active =
        conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").map_err(s)?.reply().map_err(s)?.atom;
    let back = backdrop(&conn, screen)?;
    conn.change_window_attributes(
        root,
        &x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
            .event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
    )
    .map_err(s)?;
    let mut all: Vec<Vec<Run>> = configs.iter().map(|_| Vec::new()).collect();
    for i in 0..runs {
        for (config, results) in configs.iter().zip(all.iter_mut()) {
            raise(&conn, root, back, active)?;
            let r = run_once(&conn, root, pid_atom, &config.cmd, settle)?;
            report(&format!(
                "run cfg={} i={i} map={} visible={} final={} title={} title_lead={} other={} grabs={} | {}",
                config.name,
                r.t_map,
                r.t_visible.map_or("-".into(), |v| v.to_string()),
                r.t_final.map_or("-".into(), |v| v.to_string()),
                r.t_title.map_or("-".into(), |v| v.to_string()),
                r.title_lead(),
                r.other,
                r.grabs,
                r.timeline
            ));
            results.push(r);
        }
    }
    conn.destroy_window(back).map_err(s)?;
    conn.flush().map_err(s)?;
    Ok(all)
}

/// `min/median/p90/max` in milliseconds.
#[must_use]
pub fn spread(mut v: Vec<u64>) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.sort_unstable();
    let at = |q: usize| v.get((v.len() - 1) * q / 100).copied().unwrap_or(0);
    #[expect(clippy::cast_precision_loss, reason = "microseconds to milliseconds for a report")]
    let ms = |x: u64| x as f64 / 1000.0;
    format!("{:.1}/{:.1}/{:.1}/{:.1}", ms(at(0)), ms(at(50)), ms(at(90)), ms(at(100)))
}

#[cfg(test)]
mod tests {
    use super::{differ_fraction, magenta_fraction, spread};

    #[test]
    fn classification_helpers() {
        let magenta = [0xff, 0, 0xff, 0].repeat(10);
        assert!((magenta_fraction(&magenta) - 1.0).abs() < 1e-9);
        let grey = [0x80, 0x80, 0x80, 0].repeat(10);
        assert!(magenta_fraction(&grey) < 1e-9);
        assert!(differ_fraction(&grey, &grey) < 1e-9);
        assert!((differ_fraction(&grey, &magenta) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn spread_reports_quantiles() {
        assert_eq!(spread(vec![1000, 2000, 3000, 4000, 5000]), "1.0/3.0/4.0/5.0");
        assert_eq!(spread(vec![]), "-");
    }
}
