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

/// The atoms and extension opcodes the rules need, from the server under test.
#[derive(Debug, Clone, Copy, Default)]
pub struct Names {
    pub opacity: u32,
    pub net_wm_name: u32,
    /// MIT-SHM's major opcode, if the server has it: `ShmPutImage` (minor 3) draws.
    pub shm: Option<u8>,
    /// Present's major opcode, if the server has it: `PresentPixmap` (minor 1) draws.
    pub present: Option<u8>,
}

/// `WM_NAME`, a predefined atom.
const WM_NAME: u32 = 39;

/// Whether a background pixmap value is a real pixmap: 0 is `None`, 1 is `ParentRelative`.
fn is_pixmap(p: u32) -> bool {
    p > 1
}

/// Judges `requests` for the client's top-level window (`root`'s child), given whether a
/// compositing manager was running.
#[must_use]
#[expect(clippy::too_many_lines, reason = "one rule per arm; splitting would scatter the state")]
pub fn judge(requests: &[Request], root: u32, compositor: bool, names: Names) -> Verdict {
    let opacity = names.opacity;
    let mut v = Verdict { requests: requests.len(), ..Verdict::default() };
    let Some(window) = requests.iter().find_map(|r| match r {
        Request::CreateWindow { window, parent, .. } if *parent == root => Some(*window),
        _ => None,
    }) else {
        v.violations.push("no top-level window was created".into());
        return v;
    };
    let mut hidden = false; // opacity 0 set
    let mut framed = false; // the window's background is (now) a pixmap
    let mut cleared = false; // a ClearArea since it became framed: the frame is in the window
    let mut mapped = false;
    // Each title property as last set before the first frame (its fingerprint,
    // `requests::title_key`): WM_NAME, then _NET_WM_NAME (their encodings differ).
    let mut title_before: [Option<u64>; 2] = [None, None];
    let slot = |property: u32| usize::from(property != WM_NAME);
    for r in requests {
        if let Request::ChangeProperty { window: w, property, title_key, .. } = *r
            && w == window
            && (property == WM_NAME || property == names.net_wm_name)
            && !v.presented
            && let Some(before) = title_before.get_mut(slot(property))
        {
            *before = title_key;
        }
        // After the first frame, nothing the user can see may change (M2 flicker review).
        if v.presented {
            match *r {
                // Only the folder position may join it, once counted (plan §4.8).
                Request::ChangeProperty { window: w, property, title_key, .. }
                    if w == window
                        && (property == WM_NAME || property == names.net_wm_name)
                        && (title_key.is_none()
                            || title_key
                                != title_before.get(slot(property)).copied().flatten()) =>
                {
                    v.violations.push("the title changed after the first frame".into());
                }
                Request::ChangeProperty { window: w, property, .. }
                | Request::DeleteProperty { window: w, property }
                    if w == window && property == opacity =>
                {
                    v.violations.push("the opacity changed after the first frame".into());
                }
                Request::UnmapWindow { window: w } if w == window => {
                    v.violations.push("the window was unmapped after the first frame".into());
                }
                _ => {}
            }
        }
        match *r {
            Request::CreateWindow { window: w, back_pixel, back_pixmap, .. } if w == window => {
                if back_pixel {
                    v.violations.push("the window was created with a background pixel".into());
                }
                framed = back_pixmap.is_some_and(is_pixmap);
            }
            Request::ChangeWindowAttributes { window: w, back_pixel, back_pixmap }
                if w == window =>
            {
                // Before the first frame a colour would show bare; after it, the margin colour as
                // background is what makes a resize fill new area with that colour (plan §4.2).
                if back_pixel && !v.presented {
                    v.violations.push("the window was given a background pixel".into());
                    framed = false;
                }
                if let Some(p) = back_pixmap {
                    framed = is_pixmap(p);
                    cleared = false;
                }
            }
            Request::ChangeProperty { window: w, property, first_value, .. }
                if w == window && property == opacity =>
            {
                if first_value == Some(0) {
                    hidden = true;
                } else if mapped && compositor && !v.presented {
                    if !framed {
                        v.violations.push("the opacity was raised before the frame was set".into());
                    } else if !cleared {
                        v.violations
                            .push("the opacity was raised before the frame was cleared in".into());
                    }
                    v.presented = true;
                }
            }
            Request::DeleteProperty { window: w, property }
                if w == window && property == opacity =>
            {
                if mapped && compositor && !v.presented {
                    if !framed {
                        v.violations
                            .push("the opacity was removed before the frame was set".into());
                    } else if !cleared {
                        v.violations
                            .push("the opacity was removed before the frame was cleared in".into());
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
            Request::ClearArea { window: w } if w == window => {
                if framed {
                    cleared = true;
                } else {
                    v.violations.push("drew into the window before its frame was set".into());
                }
            }
            Request::Draw { drawable: w, .. } if w == window && !framed => {
                v.violations.push("drew into the window before its frame was set".into());
            }
            // Extension drawing straight into the window: the frame must reach it only as its
            // background (docs/plan.md §6).
            Request::Extension { major, minor, first }
                if first == window
                    && ((Some(major) == names.shm && minor == 3)
                        || (Some(major) == names.present && minor == 1)) =>
            {
                v.violations.push("drew into the window through an extension".into());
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
    let names = Names {
        opacity: intern(&control, "_NET_WM_WINDOW_OPACITY")?,
        net_wm_name: intern(&control, "_NET_WM_NAME")?,
        shm: extension(&control, "MIT-SHM")?,
        present: extension(&control, "Present")?,
    };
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
        // Extension requests too (M2 review: only core ones were recorded).
        ext_requests: record::ExtRange {
            major: record::Range8 { first: 128, last: 255 },
            minor: record::Range16 { first: 0, last: u16::MAX },
        },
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
                if presented_at.is_none() && judge(&requests, root, compositor, names).presented {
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
    Ok(judge(&requests, root, compositor, names))
}

fn extension(conn: &impl x11rb::connection::Connection, name: &str) -> Result<Option<u8>, String> {
    let reply = conn
        .query_extension(name.as_bytes())
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    Ok(reply.present.then_some(reply.major_opcode))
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
    use super::{Names, judge};
    use crate::requests::Request::{
        ChangeProperty, ChangeWindowAttributes, ClearArea, ConfigureWindow, CreateWindow,
        DeleteProperty, Draw, Extension, MapWindow, UnmapWindow,
    };

    const ROOT: u32 = 0x1e2;
    const W: u32 = 0x40_0001;
    const OPACITY: u32 = 300;
    const NET_WM_NAME: u32 = 301;
    const NAMES: Names =
        Names { opacity: OPACITY, net_wm_name: NET_WM_NAME, shm: Some(130), present: Some(140) };

    /// The compositor path up to and including the present.
    fn presented() -> Vec<crate::requests::Request> {
        vec![
            create(false),
            ChangeProperty { window: W, property: OPACITY, first_value: Some(0), title_key: None },
            MapWindow { window: W },
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0x40_0005) },
            ClearArea { window: W },
            DeleteProperty { window: W, property: OPACITY },
        ]
    }

    fn create(back_pixel: bool) -> crate::requests::Request {
        CreateWindow { window: W, parent: ROOT, back_pixel, back_pixmap: Some(0) }
    }

    #[test]
    fn the_compositor_path_passes() {
        let seq = [
            create(false),
            ChangeProperty { window: W, property: OPACITY, first_value: Some(0), title_key: None },
            MapWindow { window: W },
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0x40_0005) },
            ClearArea { window: W },
            DeleteProperty { window: W, property: OPACITY },
        ];
        let v = judge(&seq, ROOT, true, NAMES);
        assert!(v.presented && v.violations.is_empty(), "{:?}", v.violations);
    }

    #[test]
    fn the_no_compositor_path_passes() {
        let seq = [
            create(false),
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0x40_0005) },
            MapWindow { window: W },
        ];
        let v = judge(&seq, ROOT, false, NAMES);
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
            let v = judge(seq, ROOT, compositor, NAMES);
            assert!(v.violations.iter().any(|m| m.contains(want)), "{want}: {:?}", v.violations);
        }
    }

    #[test]
    fn a_background_colour_after_the_first_frame_is_allowed_but_not_before() {
        let mut after = presented();
        after.push(ChangeWindowAttributes { window: W, back_pixel: true, back_pixmap: None });
        assert_eq!(judge(&after, ROOT, true, NAMES).violations, Vec::<String>::new());
        let before = [
            create(false),
            ChangeWindowAttributes { window: W, back_pixel: true, back_pixmap: None },
            MapWindow { window: W },
        ];
        let v = judge(&before, ROOT, false, NAMES).violations;
        assert!(v.iter().any(|m| m.contains("given a background pixel")), "{v:?}");
    }

    #[test]
    fn the_rules_added_by_the_m2_review_bite() {
        let after = |extra: &[crate::requests::Request]| {
            let mut seq = presented();
            seq.extend_from_slice(extra);
            judge(&seq, ROOT, true, NAMES).violations
        };
        assert_eq!(after(&[]), Vec::<String>::new());
        let has = |v: Vec<String>, want: &str| v.iter().any(|m| m.contains(want));
        for title in [39, NET_WM_NAME] {
            let v = after(&[ChangeProperty {
                window: W,
                property: title,
                first_value: None,
                title_key: None,
            }]);
            assert!(has(v, "title changed after the first frame"));
        }
        let v = after(&[ChangeProperty {
            window: W,
            property: OPACITY,
            first_value: Some(0),
            title_key: None,
        }]);
        assert!(has(v, "opacity changed after the first frame"));
        // The folder position may join the title later; nothing else may change.
        let key = |t: &str| Some(crate::requests::title_key(t.as_bytes()));
        let titled = |first: &str, later: &str| {
            let mut seq = vec![ChangeProperty {
                window: W,
                property: 39,
                first_value: None,
                title_key: key(first),
            }];
            seq.extend(presented());
            seq.push(ChangeProperty {
                window: W,
                property: 39,
                first_value: None,
                title_key: key(later),
            });
            judge(&seq, ROOT, true, NAMES).violations
        };
        assert_eq!(
            titled(
                "a.png \u{2014} 64\u{d7}48 \u{2014} 100%",
                "a.png \u{2014} 64\u{d7}48 \u{2014} 100% \u{2014} 1/2"
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            titled(
                "a.png \u{2014} 64\u{d7}48 \u{2014} note",
                "a.png \u{2014} 64\u{d7}48 \u{2014} 3/12 \u{2014} note"
            ),
            Vec::<String>::new()
        );
        assert!(has(
            titled("a.png \u{2014} 64\u{d7}48", "b.png \u{2014} 64\u{d7}48 \u{2014} 1/2"),
            "title changed"
        ));
        assert!(has(
            titled("a.png \u{2014} 64\u{d7}48", "a.png \u{2014} 64\u{d7}48 \u{2014} 1/"),
            "title changed"
        ));
        assert!(has(after(&[UnmapWindow { window: W }]), "unmapped after the first frame"));
        // No ClearArea between framing and the opacity removal.
        let mut seq = presented();
        seq.retain(|r| *r != ClearArea { window: W });
        assert!(has(judge(&seq, ROOT, true, NAMES).violations, "before the frame was cleared in"));
        // A pixmap then None: no longer framed.
        let seq = [
            create(false),
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0x40_0005) },
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(0) },
            MapWindow { window: W },
        ];
        assert!(has(judge(&seq, ROOT, false, NAMES).violations, "mapped before its frame"));
        // ParentRelative is not a frame.
        let seq = [
            create(false),
            ChangeWindowAttributes { window: W, back_pixel: false, back_pixmap: Some(1) },
            MapWindow { window: W },
        ];
        assert!(has(judge(&seq, ROOT, false, NAMES).violations, "mapped before its frame"));
        // ShmPutImage and PresentPixmap into the window.
        for (major, minor) in [(130, 3), (140, 1)] {
            let mut seq = presented();
            seq.insert(3, Extension { major, minor, first: W });
            assert!(has(judge(&seq, ROOT, true, NAMES).violations, "through an extension"));
        }
        // ShmCreatePixmap names the pixmap first, and is fine.
        let mut seq = presented();
        seq.insert(3, Extension { major: 130, minor: 5, first: 0x40_0005 });
        assert_eq!(judge(&seq, ROOT, true, NAMES).violations, Vec::<String>::new());
    }
}
