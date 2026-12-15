//! A fake clipboard manager (plan M8): takes `CLIPBOARD_MANAGER`, waits for a client's
//! `SAVE_TARGETS`, fetches the clipboard's `image/png` as a manager would, confirms the save,
//! and writes the PNG to a file. Small PNGs only: a reply that arrives by INCR is an error here
//! (the INCR path is tested by xclip's paste).
//!
//!     cartouche-probe manager OUT.png
//!
//! It prints `manager: ready` once it owns the selection, and exits 0 once it has saved.

use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, WindowClass,
};

fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Waits for the client's request and saves its clipboard to `out`, within `limit`.
///
/// # Errors
/// No server, the selection not taken, no request in time, the PNG refused or too large.
pub fn run(out: &std::path::Path, limit: Duration) -> Result<(), String> {
    let (conn, screen) = x11rb::connect(None).map_err(s)?;
    let root = conn.setup().roots.get(screen).ok_or("no screen")?.root;
    let window = conn.generate_id().map_err(s)?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .map_err(s)?;
    let atom = |name: &str| -> Result<u32, String> {
        Ok(conn.intern_atom(false, name.as_bytes()).map_err(s)?.reply().map_err(s)?.atom)
    };
    let (clipboard, manager, save) =
        (atom("CLIPBOARD")?, atom("CLIPBOARD_MANAGER")?, atom("SAVE_TARGETS")?);
    let (png, incr, saved) = (atom("image/png")?, atom("INCR")?, atom("PROBE_SAVED")?);
    conn.set_selection_owner(window, manager, x11rb::CURRENT_TIME).map_err(s)?;
    if conn.get_selection_owner(manager).map_err(s)?.reply().map_err(s)?.owner != window {
        return Err("CLIPBOARD_MANAGER was not taken".into());
    }
    #[expect(clippy::print_stdout, reason = "the ready line is the probe's report")]
    {
        println!("manager: ready");
    }
    let deadline = Instant::now() + limit;
    let next = |what: &str| -> Result<Event, String> {
        loop {
            if let Some(event) = conn.poll_for_event().map_err(s)? {
                return Ok(event);
            }
            if Instant::now() >= deadline {
                return Err(format!("no {what} in time"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let request = loop {
        if let Event::SelectionRequest(r) = next("SAVE_TARGETS request")?
            && r.selection == manager
            && r.target == save
        {
            break r;
        }
    };
    conn.convert_selection(window, clipboard, png, saved, request.time).map_err(s)?;
    conn.flush().map_err(s)?;
    let notify = loop {
        if let Event::SelectionNotify(n) = next("answer to image/png")?
            && n.requestor == window
            && n.selection == clipboard
        {
            break n;
        }
    };
    if notify.property == x11rb::NONE {
        return Err("the client refused image/png".into());
    }
    let reply = conn
        .get_property(true, window, saved, AtomEnum::ANY, 0, u32::MAX / 4)
        .map_err(s)?
        .reply()
        .map_err(s)?;
    if reply.type_ == incr {
        return Err("the PNG came by INCR, which this fake manager does not take".into());
    }
    std::fs::write(out, &reply.value).map_err(s)?;
    let confirm = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: request.time,
        requestor: request.requestor,
        selection: manager,
        target: save,
        property: request.property,
    };
    conn.send_event(false, request.requestor, EventMask::NO_EVENT, confirm).map_err(s)?;
    conn.flush().map_err(s)?;
    Ok(())
}
