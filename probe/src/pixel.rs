//! Layer 2 of the flicker gate (docs/plan.md §6): the pixel probe. Every time the viewer's window
//! could be on screen (its map, every damage, every opacity change), the client area is captured
//! and compared with an independent reference. Any visible capture that differs is flicker.
//!
//! With `compositor`, the probe is the compositing manager, in a strict policy: it owns
//! `_NET_WM_CM_Sn`, redirects every top-level window, and counts a window as shown from its map
//! unless `_NET_WM_WINDOW_OPACITY` is 0. That is stricter than xfwm4 (which waits for damage), so
//! the viewer cannot pass by relying on one compositor's habit. Without it, captures come from the
//! window itself, as the screen shows it.

use std::process::Child;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, EventMask,
    ImageFormat, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyPressEvent, MapState,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// An RGB image, row-major.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 3]>,
}

/// Reads a binary PPM (P6, maxval 255), as `tools/reference-pattern` writes.
///
/// # Errors
/// The file is not such a PPM.
pub fn read_ppm(bytes: &[u8]) -> Result<Rgb, String> {
    let mut fields = Vec::new();
    let mut at = 0usize;
    while fields.len() < 4 {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let start = at;
        while bytes.get(at).is_some_and(|b| !b.is_ascii_whitespace()) {
            at += 1;
        }
        fields.push(
            std::str::from_utf8(bytes.get(start..at).ok_or("short")?).map_err(|e| e.to_string())?,
        );
    }
    let [magic, w, h, max] = fields.as_slice() else { return Err("bad header".into()) };
    if *magic != "P6" || *max != "255" {
        return Err("not a P6 PPM with maxval 255".into());
    }
    let (width, height): (u32, u32) =
        (w.parse().map_err(|_e| "width")?, h.parse().map_err(|_e| "height")?);
    let body = bytes.get(at + 1..).ok_or("no pixels")?;
    let pixels: Vec<[u8; 3]> = body.as_chunks::<3>().0.to_vec();
    if pixels.len()
        != usize::try_from(u64::from(width) * u64::from(height)).map_err(|e| e.to_string())?
    {
        return Err("pixel count does not match the header".into());
    }
    Ok(Rgb { width, height, pixels })
}

/// One run's findings.
#[derive(Debug, Default)]
pub struct Run {
    pub captures: usize,
    pub visible: usize,
    pub reached_reference: bool,
    pub violations: Vec<String>,
}

/// What the visible client area must be.
#[derive(Debug, Clone, Copy)]
pub enum Expect<'a> {
    /// Exactly this image, from the first visible capture on (a generated pattern).
    Exact(&'a Rgb),
    /// A decoded image: every visible capture equal to the final one (nothing intermediate is
    /// ever shown), and the final one within `max_mean_milli`/1000 mean difference per channel of
    /// an independent reference (another decoder and resampler cannot match to the bit).
    Close { reference: &'a Rgb, max_mean_milli: u64 },
    /// An animation: every visible capture equal to one of these frames, and at least three of
    /// them seen (it plays). With `timing` (each frame's delay in ms), also never early: no frame
    /// is replaced sooner than its delay less [`EARLY_MARGIN_MS`], and at least
    /// [`TIMED_CHANGES`] changes are seen. One-sided, so a loaded host cannot fail it: load only
    /// makes frames later.
    OneOf { frames: &'a [Rgb], timing: Option<&'a [u32]> },
}

/// How much earlier than its delay a frame may seem replaced: the probe's capture of a frame
/// can lag its present by this much more than the capture of the next.
const EARLY_MARGIN_MS: u128 = 100;

/// Frame changes a timed animation must show (the watch ends after 8 s).
const TIMED_CHANGES: usize = 6;

/// The frame changes seen, in order: which frame appeared, and when (ms from the start).
fn changes(seen: &[(Rgb, String, bool, u128)], frames: &[Rgb]) -> Vec<(usize, u128)> {
    let mut out: Vec<(usize, u128)> = Vec::new();
    for (img, _, _, ms) in seen {
        if let Some(i) = frames.iter().position(|f| f == img)
            && out.last().is_none_or(|(last, _)| *last != i)
        {
            out.push((i, *ms));
        }
    }
    out
}

/// How many different frames an animation must be seen to show.
fn frames_needed(frames: &[Rgb]) -> usize {
    frames.len().min(3)
}

impl Expect<'_> {
    fn reference(self) -> &'static str {
        match self {
            Self::Exact(_) => "the reference",
            Self::Close { .. } => "the final frame",
            Self::OneOf { .. } => "every frame",
        }
    }
}

/// Mean absolute difference per channel, in thousandths; `None` if the sizes differ.
fn mean_milli(a: &Rgb, b: &Rgb) -> Option<u64> {
    if (a.width, a.height) != (b.width, b.height) || a.pixels.is_empty() {
        return None;
    }
    let total: u64 = a
        .pixels
        .iter()
        .zip(&b.pixels)
        .map(|(x, y)| x.iter().zip(y).map(|(p, q)| u64::from(p.abs_diff(*q))).sum::<u64>())
        .sum();
    Some(total * 1000 / (a.pixels.len() as u64 * 3))
}

/// A key pressed once the first reference has shown and settled, and the image every later
/// visible capture must reach: until it does, only the first reference may show (a re-present
/// must replace one whole frame with another, docs/plan.md §6).
#[derive(Debug, Clone, Copy)]
pub struct Then<'a> {
    pub action: Action,
    pub reference: &'a Rgb,
    /// The old picture as bit gravity keeps it at the new size, when the action changes the
    /// window's size (a resize, fullscreen): until the new frame shows, every pixel must be
    /// this picture's or the margin colour (newly exposed area, plan §4.2). The old frame at
    /// its old size is held to the same rule. A change of the same size allows neither.
    pub between: Option<&'a Rgb>,
    /// The window's background colour, which exposed areas show during a resize.
    pub margin: [u8; 3],
    /// The URI [`Action::Drop`] drops.
    pub drop: Option<&'a str>,
}

/// Whether `img` is `picture` with some pixels replaced by `margin` (and nothing else).
fn picture_or_margin(img: &Rgb, picture: &Rgb, margin: [u8; 3]) -> bool {
    (img.width, img.height) == (picture.width, picture.height)
        && img.pixels.iter().zip(&picture.pixels).all(|(p, q)| p == q || *p == margin)
}

/// What the probe does once the first frame has settled.
#[derive(Debug, Clone, Copy)]
pub enum Action {
    /// Presses the key with this keysym.
    /// With Ctrl held, if the second is true.
    Key(u32, bool),
    /// Drops [`Then::drop`]'s URI on the window (XDND, from a thread of its own).
    Drop,
    /// Asks for this client size (through the window manager, as a user's resize would).
    Resize(u16, u16),
}

/// The keycode and Shift state that type `keysym`, from the server's keyboard mapping.
fn keycode_for(conn: &RustConnection, keysym: u32) -> Result<Option<(u8, u16)>, String> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let reply = conn
        .get_keyboard_mapping(min, max.saturating_sub(min).saturating_add(1))
        .map_err(s)?
        .reply()
        .map_err(s)?;
    let per = usize::from(reply.keysyms_per_keycode).max(1);
    Ok(reply.keysyms.chunks(per).enumerate().find_map(|(i, syms)| {
        let column = syms.iter().take(2).position(|&k| k == keysym)?;
        let code = min.checked_add(u8::try_from(i).ok()?)?;
        Some((code, u16::from(column == 1)))
    }))
}

/// Sends a key press and release to `window`, as a synthetic event.
fn press(
    conn: &RustConnection,
    root: u32,
    window: u32,
    keysym: u32,
    ctrl: bool,
) -> Result<(), String> {
    let (code, shift) = keycode_for(conn, keysym)?.ok_or("no key types that keysym")?;
    // ControlMask is bit 2 of the state.
    let state = if ctrl { shift | 4 } else { shift };
    // The pointer to (w/4, h/3) in the window first, so a key that zooms about the pointer
    // (`1`, `+`) has a known point, and one that is not the centre (zoom's fallback when the
    // pointer is outside). No other key reads it.
    let geometry = conn.get_geometry(window).map_err(s)?.reply().map_err(s)?;
    let (cx, cy) = (geometry.width / 4, geometry.height / 3);
    let to = (i16::try_from(cx).unwrap_or(0), i16::try_from(cy).unwrap_or(0));
    conn.warp_pointer(x11rb::NONE, window, 0, 0, 0, 0, to.0, to.1).map_err(s)?;
    for response_type in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
        let event = KeyPressEvent {
            response_type,
            detail: code,
            sequence: 0,
            time: x11rb::CURRENT_TIME,
            root,
            event: window,
            child: x11rb::NONE,
            root_x: 0,
            root_y: 0,
            event_x: 0,
            event_y: 0,
            state: state.into(),
            same_screen: true,
        };
        let mask = if response_type == KEY_PRESS_EVENT {
            EventMask::KEY_PRESS
        } else {
            EventMask::KEY_RELEASE
        };
        conn.send_event(false, window, mask, event).map_err(s)?;
    }
    conn.flush().map_err(s)?;
    Ok(())
}

/// Watches one start of the viewer.
///
/// # Errors
/// The server lacks Composite or Damage, the window never appears, or the connection fails.
#[expect(clippy::too_many_lines, reason = "one observation loop, read top to bottom")]
pub fn watch(
    spawn: impl FnOnce() -> std::io::Result<Child>,
    compositor: bool,
    expect: Expect<'_>,
    then: Option<Then<'_>>,
    settle: Duration,
) -> Result<Run, String> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = conn.setup().roots.get(screen).ok_or("no screen")?.root;
    let opacity =
        conn.intern_atom(false, b"_NET_WM_WINDOW_OPACITY").map_err(s)?.reply().map_err(s)?.atom;
    let pid_atom = conn.intern_atom(false, b"_NET_WM_PID").map_err(s)?.reply().map_err(s)?.atom;
    conn.damage_query_version(1, 1).map_err(s)?.reply().map_err(s)?;
    if compositor {
        conn.composite_query_version(0, 4).map_err(s)?.reply().map_err(s)?;
        crate::own_cm_selection(&conn, screen, root)?;
        conn.composite_redirect_subwindows(root, composite::Redirect::MANUAL).map_err(s)?;
    }
    conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
    )
    .map_err(s)?;
    conn.sync().map_err(s)?;
    while conn.poll_for_event().map_err(s)?.is_some() {}

    let mut child = spawn().map_err(s)?;
    // A failure says whether the viewer had already gone, and how (M8: under host load it
    // vanished now and then without a word, and the reason could not be told).
    let mut observe = || -> Result<Run, String> {
        let pid = child.id();
        let start = Instant::now();
        let mut run = Run::default();
        let found = find_window(&conn, root, pid_atom, pid, start + Duration::from_secs(5))?;
        let Some((frame, client)) = found else {
            child.kill().map_err(s)?;
            return Err("the viewer's window never appeared".into());
        };
        conn.change_window_attributes(
            client,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(s)?;
        let target = if compositor { frame } else { client };
        let dmg = conn.generate_id().map_err(s)?;
        conn.damage_create(dmg, target, damage::ReportLevel::NON_EMPTY).map_err(s)?;
        conn.sync().map_err(s)?;

        // Every visible capture, with when and why it was taken, and whether the key had been
        // pressed; judged at the end.
        let mut seen: Vec<(Rgb, String, bool, u128)> = Vec::new();
        let mut pressed = false;
        let capture = |run: &mut Run,
                       seen: &mut Vec<(Rgb, String, bool, u128)>,
                       why: &str,
                       after: bool|
         -> Result<(), String> {
            run.captures += 1;
            if compositor && hidden(&conn, client, opacity)? {
                return Ok(());
            }
            run.visible += 1;
            let Some(img) = grab(&conn, compositor, frame, client)? else { return Ok(()) };
            run.reached_reference |= match expect {
                Expect::Exact(reference) => img == *reference,
                Expect::Close { reference, max_mean_milli } => {
                    mean_milli(&img, reference).is_some_and(|m| m <= max_mean_milli)
                }
                // Judged over everything seen, below.
                Expect::OneOf { .. } => false,
            };
            let ms = start.elapsed().as_millis();
            seen.push((img, format!("{why} at {ms} ms"), after, ms));
            Ok(())
        };
        // Strict: the window counts as shown from its map.
        capture(&mut run, &mut seen, "map", false)?;
        let mut reached_at: Option<Instant> = None;
        let mut phase_start = start;
        loop {
            if let Expect::OneOf { frames, timing } = expect {
                let distinct =
                    frames.iter().filter(|f| seen.iter().any(|(img, _, _, _)| img == *f)).count();
                let timed = timing.is_none_or(|_| changes(&seen, frames).len() > TIMED_CHANGES);
                run.reached_reference = distinct >= frames_needed(frames) && timed;
            }
            let reached_now = if pressed {
                seen.iter()
                    .any(|(img, _, after, _)| *after && then.is_some_and(|t| img == t.reference))
            } else {
                run.reached_reference
            };
            if reached_now && reached_at.is_none() {
                reached_at = Some(Instant::now());
            }
            let limit = reached_at.map_or(phase_start + Duration::from_secs(8), |t| t + settle);
            if Instant::now() >= limit {
                match then {
                    Some(t) if !pressed && reached_at.is_some() => {
                        match t.action {
                            Action::Key(keysym, ctrl) => press(&conn, root, client, keysym, ctrl)?,
                            Action::Drop => {
                                let uri = t.drop.unwrap_or_default().to_owned();
                                // Its own connection and thread: the watch goes on capturing. A drop
                                // that fails shows as the new image never shown.
                                std::thread::spawn(move || {
                                    crate::xdnd::drop(client, &uri, Duration::from_secs(10))
                                });
                            }
                            Action::Resize(w, h) => {
                                let size = ConfigureWindowAux::new()
                                    .width(u32::from(w))
                                    .height(u32::from(h));
                                conn.configure_window(client, &size).map_err(s)?;
                                conn.flush().map_err(s)?;
                            }
                        }
                        pressed = true;
                        reached_at = None;
                        phase_start = Instant::now();
                        continue;
                    }
                    _ => break,
                }
            }
            let Some(event) = conn.poll_for_event().map_err(s)? else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            match event {
                Event::DamageNotify(_) => {
                    conn.damage_subtract(dmg, x11rb::NONE, x11rb::NONE).map_err(s)?;
                    capture(&mut run, &mut seen, "damage", pressed)?;
                }
                Event::PropertyNotify(p) if p.window == client && p.atom == opacity => {
                    capture(&mut run, &mut seen, "opacity change", pressed)?;
                }
                _ => {}
            }
        }
        child.kill().map_err(s)?;
        child.wait().map_err(s)?;
        // The standard every visible capture is held to: the reference, or the final frame.
        let standard = match expect {
            Expect::Exact(reference) => Some(reference.clone()),
            Expect::Close { .. } => {
                seen.iter().rev().find(|c| !c.2).map(|(img, _, _, _)| img.clone())
            }
            Expect::OneOf { frames, timing } => {
                for (img, when, _, _) in &seen {
                    if !frames.contains(img) && run.violations.len() < 8 {
                        dump(img, run.violations.len());
                        run.violations.push(format!(
                            "{when}: the visible client area ({}x{}) is none of the {} frames",
                            img.width,
                            img.height,
                            frames.len()
                        ));
                    }
                }
                if let Some(delays) = timing {
                    let seq = changes(&seen, frames);
                    for pair in seq.windows(2) {
                        let [(i, shown), (_, replaced)] = pair else { continue };
                        let delay = u128::from(delays.get(*i).copied().unwrap_or(0));
                        let held = replaced.saturating_sub(*shown);
                        if held.saturating_add(EARLY_MARGIN_MS) < delay && run.violations.len() < 8
                        {
                            run.violations.push(format!(
                                "frame {i} was replaced after {held} ms, before its delay of {delay} ms"
                            ));
                        }
                    }
                    let n = seq.len().saturating_sub(1);
                    if n < TIMED_CHANGES {
                        run.violations.push(format!("only {n} frame changes in the watch"));
                    }
                }
                None
            }
        };
        if let Some(standard) = standard {
            for (img, when, after, _) in &seen {
                // After the key, the new reference is allowed too; nothing else ever is.
                let allowed = *img == standard
                    || (*after
                        && then.is_some_and(|t| {
                            *img == *t.reference
                                || ((t.reference.width, t.reference.height)
                                    != (standard.width, standard.height)
                                    && (picture_or_margin(img, &standard, t.margin)
                                        || t.between
                                            .is_some_and(|b| picture_or_margin(img, b, t.margin))))
                        }));
                if !allowed && run.violations.len() < 8 {
                    dump(img, run.violations.len());
                    run.violations.push(format!(
                        "{when}: the visible client area ({}x{}) differs from {} ({}x{}) in {} pixels",
                        img.width,
                        img.height,
                        expect.reference(),
                        standard.width,
                        standard.height,
                        differing(img, &standard),
                    ));
                }
            }
        }
        if !run.reached_reference {
            let detail = match (expect, seen.last()) {
                (Expect::Close { reference, .. }, Some((last, _, _, _))) => {
                    mean_milli(last, reference).map_or(" (sizes differ)".to_owned(), |m| {
                        format!(" (mean difference {m}/1000)")
                    })
                }
                _ => String::new(),
            };
            run.violations.push(format!("the reference image was never shown{detail}"));
        }
        if let Some(t) = then {
            if !pressed {
                run.violations
                    .push("the action never happened (the first frame never settled)".into());
            } else if !seen.iter().any(|(img, _, after, _)| *after && img == t.reference) {
                run.violations.push("the image after the action was never shown".into());
            }
        }
        Ok(run)
    };
    observe().map_err(|e| {
        let gone = match child.try_wait() {
            Ok(Some(status)) => format!(" (the viewer had exited: {status})"),
            Ok(None) | Err(_) => String::new(),
        };
        drop(child.kill());
        drop(child.wait());
        format!("{e}{gone}")
    })
}

/// Writes a violating capture to `$CARTOUCHE_PROBE_DUMP/violation-N.ppm`, when that is set: a
/// debugging aid; the verdict never depends on it.
fn dump(img: &Rgb, n: usize) {
    let Some(dir) = std::env::var_os("CARTOUCHE_PROBE_DUMP") else { return };
    let mut ppm = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
    for px in &img.pixels {
        ppm.extend_from_slice(px);
    }
    let path = std::path::Path::new(&dir).join(format!("violation-{n}.ppm"));
    if std::fs::write(path, ppm).is_err() {}
}

pub(crate) fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The top-level frame the window manager made for the viewer, and the viewer's own window
/// inside it (the one whose `_NET_WM_PID` is `pid`).
pub(crate) fn find_window(
    conn: &RustConnection,
    root: u32,
    pid_atom: u32,
    pid: u32,
    deadline: Instant,
) -> Result<Option<(u32, u32)>, String> {
    // Every top-level mapped since the viewer started is a candidate until the viewer's window
    // is found inside one. A frame can be mapped before the window manager has reparented the
    // client into it, so a candidate that does not hold it yet is asked again, not dropped: once
    // dropping it made the gate fail now and then ("the viewer's window never appeared").
    let mut candidates: Vec<u32> = Vec::new();
    let mut next_scan = Instant::now();
    while Instant::now() < deadline {
        // A fallback that needs no MapNotify: every 50 ms, every top-level is a candidate too
        // (M4: the window still went unfound now and then, with and without the sync counter).
        if Instant::now() >= next_scan {
            next_scan = Instant::now() + Duration::from_millis(50);
            for top in conn.query_tree(root).map_err(s)?.reply().map_err(s)?.children {
                if !candidates.contains(&top) {
                    candidates.push(top);
                }
            }
        }
        while let Some(event) = conn.poll_for_event().map_err(s)? {
            if let Event::MapNotify(m) = event
                && m.event == root
                && !m.override_redirect
                && !candidates.contains(&m.window)
            {
                candidates.push(m.window);
            }
        }
        for &frame in &candidates {
            // The candidate may have been destroyed meanwhile; that is not an error here.
            if let Ok(Some(client)) = find_client(conn, frame, pid_atom, pid, 4) {
                // The scan can meet the viewer's window before the window manager frames it, and
                // it stays a candidate after. It is no frame then, and every capture through it
                // comes back empty: "the reference image was never shown" (2026-12-22). It
                // stands for itself only if it is on screen with no frame around it, as with no
                // window manager.
                if frame == client && !unframed(conn, root, client) {
                    continue;
                }
                return Ok(Some((frame, client)));
            }
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    Ok(None)
}

/// Whether the window is on screen directly under the root; one that has gone is not.
fn unframed(conn: &RustConnection, root: u32, window: u32) -> bool {
    let viewable = conn
        .get_window_attributes(window)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|a| a.map_state == MapState::VIEWABLE);
    // Asked second: a window seen on screen is never framed later, only before it is mapped.
    viewable
        && conn
            .query_tree(window)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|tree| tree.parent == root)
}

fn find_client(
    conn: &RustConnection,
    w: u32,
    pid_atom: u32,
    pid: u32,
    depth: u8,
) -> Result<Option<u32>, String> {
    let reply = conn
        .get_property(false, w, pid_atom, AtomEnum::CARDINAL, 0, 1)
        .map_err(s)?
        .reply()
        .map_err(s)?;
    if reply.value32().and_then(|mut v| v.next()) == Some(pid) {
        return Ok(Some(w));
    }
    if depth == 0 {
        return Ok(None);
    }
    for c in conn.query_tree(w).map_err(s)?.reply().map_err(s)?.children {
        if let Some(found) = find_client(conn, c, pid_atom, pid, depth - 1)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn hidden(conn: &RustConnection, client: u32, opacity: u32) -> Result<bool, String> {
    let reply = conn
        .get_property(false, client, opacity, AtomEnum::CARDINAL, 0, 1)
        .map_err(s)?
        .reply()
        .map_err(s)?;
    Ok(reply.value32().and_then(|mut v| v.next()) == Some(0))
}

/// The client's size, and where it lies in `frame`.
fn place(conn: &RustConnection, frame: u32, client: u32) -> Result<(u16, u16, i16, i16), String> {
    let geom = conn.get_geometry(client).map_err(s)?.reply().map_err(s)?;
    let at = conn.translate_coordinates(client, frame, 0, 0).map_err(s)?.reply().map_err(s)?;
    Ok((geom.width, geom.height, at.dst_x, at.dst_y))
}

/// The client area as it would be composited (from the frame's redirected pixmap) or as the
/// screen shows it (the window itself).
///
/// The size and the pixels take separate requests, and the window can change size in between: the
/// old size cut from the new picture then looked like a wrong frame (fullscreen, on a loaded
/// machine, 2026-12-22). So a capture during which the window changed is taken again. A window that
/// holds still and shows the wrong thing is reported as before. Grabbing the server would be
/// simpler, but would hold back the viewer and window manager being timed.
fn grab(
    conn: &RustConnection,
    compositor: bool,
    frame: u32,
    client: u32,
) -> Result<Option<Rgb>, String> {
    let mut before = place(conn, frame, client)?;
    loop {
        let (w, h, x, y) = before;
        let reply = if compositor {
            let pixmap = conn.generate_id().map_err(s)?;
            conn.composite_name_window_pixmap(frame, pixmap).map_err(s)?;
            let img =
                conn.get_image(ImageFormat::Z_PIXMAP, pixmap, x, y, w, h, !0).map_err(s)?.reply();
            conn.free_pixmap(pixmap).map_err(s)?;
            img
        } else {
            conn.get_image(ImageFormat::Z_PIXMAP, client, 0, 0, w, h, !0).map_err(s)?.reply()
        };
        // The window can vanish between the event and the capture.
        let Ok(after) = place(conn, frame, client) else { return Ok(None) };
        if after != before {
            before = after;
            continue;
        }
        let Ok(reply) = reply else { return Ok(None) };
        let pixels = reply.data.as_chunks::<4>().0.iter().map(|&[b, g, r, _]| [r, g, b]).collect();
        return Ok(Some(Rgb { width: u32::from(w), height: u32::from(h), pixels }));
    }
}

fn differing(a: &Rgb, b: &Rgb) -> usize {
    if (a.width, a.height) != (b.width, b.height) {
        return a.pixels.len().max(b.pixels.len());
    }
    a.pixels.iter().zip(&b.pixels).filter(|(x, y)| x != y).count()
}

#[cfg(test)]
mod tests {
    use super::read_ppm;

    #[test]
    fn frame_changes_are_counted_once_each_in_order() {
        let px = |v: u8| super::Rgb { width: 1, height: 1, pixels: vec![[v, v, v]] };
        let frames = [px(1), px(2)];
        let seen: Vec<(super::Rgb, String, bool, u128)> =
            [(1, 0), (1, 40), (9, 50), (2, 310), (2, 330), (1, 620)]
                .into_iter()
                .map(|(v, ms)| (px(v), String::new(), false, ms))
                .collect();
        // Repeats and foreign captures are not changes.
        assert_eq!(super::changes(&seen, &frames), vec![(0, 0), (1, 310), (0, 620)]);
    }

    #[test]
    fn a_resize_may_show_the_old_picture_or_the_margin_colour_and_nothing_else() {
        use super::{Rgb, picture_or_margin};
        let picture = Rgb { width: 2, height: 1, pixels: vec![[1, 2, 3], [4, 5, 6]] };
        let img = |pixels| Rgb { width: 2, height: 1, pixels };
        assert!(picture_or_margin(&img(vec![[1, 2, 3], [4, 5, 6]]), &picture, [0, 0, 0]));
        assert!(picture_or_margin(&img(vec![[0, 0, 0], [4, 5, 6]]), &picture, [0, 0, 0]));
        assert!(!picture_or_margin(&img(vec![[9, 9, 9], [4, 5, 6]]), &picture, [0, 0, 0]));
        let other_size = Rgb { width: 1, height: 1, pixels: vec![[1, 2, 3]] };
        assert!(!picture_or_margin(&other_size, &picture, [0, 0, 0]));
    }

    #[test]
    fn a_ppm_is_read() {
        let mut ppm = b"P6\n2 1\n255\n".to_vec();
        ppm.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let img = read_ppm(&ppm).unwrap();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.pixels, vec![[1, 2, 3], [4, 5, 6]]);
    }

    #[test]
    fn a_short_ppm_is_refused() {
        assert!(read_ppm(b"P6\n2 1\n255\n\x01\x02").is_err());
    }
}
