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
    AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, ImageFormat,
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

/// Watches one start of the viewer.
///
/// # Errors
/// The server lacks Composite or Damage, the window never appears, or the connection fails.
pub fn watch(
    spawn: impl FnOnce() -> std::io::Result<Child>,
    compositor: bool,
    reference: &Rgb,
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

    let capture = |run: &mut Run, why: &str| -> Result<(), String> {
        run.captures += 1;
        if compositor && hidden(&conn, client, opacity)? {
            return Ok(());
        }
        run.visible += 1;
        let Some(img) = grab(&conn, compositor, frame, client)? else { return Ok(()) };
        if img == *reference {
            run.reached_reference = true;
        } else if run.violations.len() < 8 {
            let differ = differing(&img, reference);
            run.violations.push(format!(
                "{why} at {} ms: the visible client area ({}x{}) differs from the reference ({}x{}) in {differ} pixels",
                start.elapsed().as_millis(),
                img.width,
                img.height,
                reference.width,
                reference.height,
            ));
        } else {
            run.violations.push(format!("{why}: differs"));
        }
        Ok(())
    };
    // Strict: the window counts as shown from its map.
    capture(&mut run, "map")?;
    let mut reached_at: Option<Instant> = None;
    loop {
        if run.reached_reference && reached_at.is_none() {
            reached_at = Some(Instant::now());
        }
        let limit = reached_at.map_or(start + Duration::from_secs(8), |t| t + settle);
        if Instant::now() >= limit {
            break;
        }
        let Some(event) = conn.poll_for_event().map_err(s)? else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        match event {
            Event::DamageNotify(_) => {
                conn.damage_subtract(dmg, x11rb::NONE, x11rb::NONE).map_err(s)?;
                capture(&mut run, "damage")?;
            }
            Event::PropertyNotify(p) if p.window == client && p.atom == opacity => {
                capture(&mut run, "opacity change")?;
            }
            _ => {}
        }
    }
    child.kill().map_err(s)?;
    child.wait().map_err(s)?;
    if !run.reached_reference {
        run.violations.push("the reference image was never shown".into());
    }
    Ok(run)
}

fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The top-level frame the window manager made for the viewer, and the viewer's own window
/// inside it (the one whose `_NET_WM_PID` is `pid`).
fn find_window(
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
    while Instant::now() < deadline {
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
                return Ok(Some((frame, client)));
            }
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    Ok(None)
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

/// The client area as it would be composited (from the frame's redirected pixmap) or as the
/// screen shows it (the window itself).
fn grab(
    conn: &RustConnection,
    compositor: bool,
    frame: u32,
    client: u32,
) -> Result<Option<Rgb>, String> {
    let geom = conn.get_geometry(client).map_err(s)?.reply().map_err(s)?;
    let (w, h) = (geom.width, geom.height);
    let reply = if compositor {
        let at = conn.translate_coordinates(client, frame, 0, 0).map_err(s)?.reply().map_err(s)?;
        let pixmap = conn.generate_id().map_err(s)?;
        conn.composite_name_window_pixmap(frame, pixmap).map_err(s)?;
        let img = conn
            .get_image(ImageFormat::Z_PIXMAP, pixmap, at.dst_x, at.dst_y, w, h, !0)
            .map_err(s)?
            .reply();
        conn.free_pixmap(pixmap).map_err(s)?;
        img
    } else {
        conn.get_image(ImageFormat::Z_PIXMAP, client, 0, 0, w, h, !0).map_err(s)?.reply()
    };
    // The window can vanish between the event and the capture.
    let Ok(reply) = reply else { return Ok(None) };
    let pixels = reply.data.as_chunks::<4>().0.iter().map(|&[b, g, r, _]| [r, g, b]).collect();
    Ok(Some(Rgb { width: u32::from(w), height: u32::from(h), pixels }))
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
