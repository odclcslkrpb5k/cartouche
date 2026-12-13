//! Layer 1 of the flicker gate (docs/plan.md §6): the protocol oracle. X RECORD logs every request
//! the viewer sends, on the server side, and the rules below judge the startup sequence for its
//! top-level window. Deterministic: it reads what was asked for, not what a frame happened to
//! show, and it owes nothing to the viewer's own counters.

use crate::requests::{Request, parse};
use std::process::Child;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::record::{self, ConnectionExt as _};
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::wrapper::ConnectionExt as _;

/// What the oracle saw, and every rule the sequence broke.
#[derive(Debug, Default)]
pub struct Verdict {
    pub requests: usize,
    pub presented: bool,
    pub violations: Vec<String>,
}

/// Judges `requests` for the client's top-level window (`root`'s child), given whether a
/// compositing manager was running and the `_NET_WM_WINDOW_OPACITY` atom.
#[must_use]
pub fn judge(requests: &[Request], root: u32, compositor: bool, opacity: u32) -> Verdict {
    let mut v = Verdict { requests: requests.len(), ..Verdict::default() };
    let Some(window) = requests.iter().find_map(|r| match r {
        Request::CreateWindow { window, parent, .. } if *parent == root => Some(*window),
        _ => None,
    }) else {
        v.violations.push("no top-level window was created".into());
        return v;
    };
    let mut hidden = false; // opacity 0 set
    let mut framed = false; // a background pixmap set
    let mut mapped = false;
    for r in requests {
        match *r {
            Request::CreateWindow { window: w, back_pixel, back_pixmap, .. } if w == window => {
                if back_pixel {
                    v.violations.push("the window was created with a background pixel".into());
                }
                framed |= back_pixmap.is_some_and(|p| p != 0);
            }
            Request::ChangeWindowAttributes { window: w, back_pixel, back_pixmap }
                if w == window =>
            {
                if back_pixel {
                    v.violations.push("the window was given a background pixel".into());
                }
                framed |= back_pixmap.is_some_and(|p| p != 0);
            }
            Request::ChangeProperty { window: w, property, first_value }
                if w == window && property == opacity =>
            {
                if first_value == Some(0) {
                    hidden = true;
                } else if mapped && compositor {
                    if !framed {
                        v.violations.push("the opacity was raised before the frame was set".into());
                    }
                    v.presented = true;
                }
            }
            Request::DeleteProperty { window: w, property }
                if w == window && property == opacity =>
            {
                if mapped && compositor {
                    if !framed {
                        v.violations
                            .push("the opacity was removed before the frame was set".into());
                    }
                    v.presented = true;
                }
            }
            Request::MapWindow { window: w } if w == window => {
                if compositor && !hidden {
                    v.violations.push("mapped without opacity 0 while a compositor runs".into());
                }
                if !compositor {
                    if !framed {
                        v.violations.push(
                            "mapped before its frame was its background (no compositor)".into(),
                        );
                    }
                    v.presented = true;
                }
                mapped = true;
            }
            Request::ConfigureWindow { window: w } if w == window && mapped => {
                v.violations.push("the window was moved or resized after map".into());
            }
            Request::ClearArea { window: w } | Request::Draw { drawable: w, .. }
                if w == window && !framed =>
            {
                v.violations.push("drew into the window before its frame was set".into());
            }
            _ => {}
        }
    }
    if !v.presented {
        v.violations.push("the first frame was never presented".into());
    }
    v
}

/// Records the requests `spawn` makes until it presents (or `deadline` passes), plus `settle`.
///
/// # Errors
/// The X server lacks RECORD, or the connection fails.
pub fn record(
    spawn: impl FnOnce() -> std::io::Result<Child>,
    compositor: bool,
    deadline: Duration,
    settle: Duration,
) -> Result<Verdict, String> {
    let (control, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let (data, _) = x11rb::connect(None).map_err(|e| e.to_string())?;
    let root = control.setup().roots.get(screen).ok_or("no screen")?.root;
    let opacity = intern(&control, "_NET_WM_WINDOW_OPACITY")?;
    if compositor {
        crate::own_cm_selection(&control, screen, root)?;
    }
    control
        .record_query_version(1, 13)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    let context = control.generate_id().map_err(|e| e.to_string())?;
    let range = record::Range {
        core_requests: record::Range8 { first: 1, last: 127 },
        client_died: true,
        ..record::Range::default()
    };
    control
        .record_create_context(context, 0, &[record::CS::FUTURE_CLIENTS.into()], &[range])
        .map_err(|e| e.to_string())?;
    control.sync().map_err(|e| e.to_string())?;

    // The data connection blocks inside EnableContext; its replies arrive on this thread.
    let (tx, rx) = mpsc::channel::<(u8, Vec<u8>)>();
    let reader = std::thread::spawn(move || {
        if let Ok(cookie) = data.record_enable_context(context) {
            for reply in cookie.flatten() {
                if tx.send((reply.category, reply.data)).is_err() {
                    break;
                }
            }
        }
    });
    // Category 4 (StartOfData) means recording has begun.
    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok((4, _)) => break,
            Ok(_) => {}
            Err(_) => return Err("RECORD never started".into()),
        }
    }
    let mut child = spawn().map_err(|e| e.to_string())?;
    let mut requests = Vec::new();
    let start = Instant::now();
    let mut presented_at: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let limit = presented_at.map_or(start + deadline, |p| p + settle);
        if now >= limit {
            break;
        }
        match rx.recv_timeout(limit - now) {
            // Category 1: FromClient, the client's own requests.
            Ok((1, bytes)) => {
                requests.extend(parse(&bytes));
                if presented_at.is_none() && judge(&requests, root, compositor, opacity).presented {
                    presented_at = Some(Instant::now());
                }
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    child.kill().map_err(|e| e.to_string())?;
    child.wait().map_err(|e| e.to_string())?;
    control.record_disable_context(context).map_err(|e| e.to_string())?;
    control.record_free_context(context).map_err(|e| e.to_string())?;
    control.sync().map_err(|e| e.to_string())?;
    drop(rx);
    if reader.join().is_err() {
        return Err("the RECORD reader panicked".into());
    }
    Ok(judge(&requests, root, compositor, opacity))
}

fn intern(conn: &impl x11rb::connection::Connection, name: &str) -> Result<u32, String> {
    Ok(conn
        .intern_atom(false, name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?
        .atom)
}

#[cfg(test)]
mod tests {
    use super::judge;
    use crate::requests::Request::{
        ChangeProperty, ChangeWindowAttributes, ClearArea, ConfigureWindow, CreateWindow,
        DeleteProperty, Draw, MapWindow,
    };

    const ROOT: u32 = 0x1e2;
    const W: u32 = 0x40_0001;
    const OPACITY: u32 = 300;

    fn create(back_pixel: bool) -> crate::requests::Request {
        CreateWindow { window: W, parent: ROOT, back_pixel, back_pixmap: Some(0) }
    }

    #[test]
    fn the_compositor_path_passes() {
        let seq = [
            create(false),
            ChangeProperty { window: W, property: OPACITY, first_value: Some(0) },
            MapWindow { window: W },
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0x40_0005) },
            ClearArea { window: W },
            DeleteProperty { window: W, property: OPACITY },
        ];
        let v = judge(&seq, ROOT, true, OPACITY);
        assert!(v.presented && v.violations.is_empty(), "{:?}", v.violations);
    }

    #[test]
    fn the_no_compositor_path_passes() {
        let seq = [
            create(false),
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0x40_0005) },
            MapWindow { window: W },
        ];
        let v = judge(&seq, ROOT, false, OPACITY);
        assert!(v.presented && v.violations.is_empty(), "{:?}", v.violations);
    }

    #[test]
    fn each_rule_bites() {
        let cases: [(&[crate::requests::Request], bool, &str); 6] = [
            (&[create(true), MapWindow { window: W }], false, "created with a background pixel"),
            (&[create(false), MapWindow { window: W }], true, "mapped without opacity 0"),
            (&[create(false), MapWindow { window: W }], false, "mapped before its frame"),
            (&[create(false), Draw { drawable: W, opcode: 72 }], false, "drew into the window"),
            (
                &[
                    create(false),
                    ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(5) },
                    MapWindow { window: W },
                    ConfigureWindow { window: W },
                ],
                false,
                "moved or resized after map",
            ),
            (&[create(false)], false, "never presented"),
        ];
        for (seq, compositor, want) in cases {
            let v = judge(seq, ROOT, compositor, OPACITY);
            assert!(v.violations.iter().any(|m| m.contains(want)), "{want}: {:?}", v.violations);
        }
    }
}
