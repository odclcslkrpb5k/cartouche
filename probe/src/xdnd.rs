//! A fake XDND drag source (plan M8): drops one URI on a window, on a connection of its own, as
//! a file manager would (protocol version 5): Enter offering `text/uri-list`, Position, an
//! accepting Status awaited, Drop, the list served on request, and Finished awaited.

use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Drops `uri` on `target` (the window with `XdndAware`), within `limit`.
///
/// # Errors
/// No server, or the target never accepts, never asks for the list, or never finishes.
pub fn drop(target: u32, uri: &str, limit: Duration) -> Result<(), String> {
    let (conn, screen) = x11rb::connect(None).map_err(s)?;
    let root = conn.setup().roots.get(screen).ok_or("no screen")?.root;
    let source = conn.generate_id().map_err(s)?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        source,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )
    .map_err(s)?;
    let atom = |name: &str| -> Result<u32, String> {
        Ok(conn.intern_atom(false, name.as_bytes()).map_err(s)?.reply().map_err(s)?.atom)
    };
    let (enter, position, status) =
        (atom("XdndEnter")?, atom("XdndPosition")?, atom("XdndStatus")?);
    let (drop_msg, finished, selection) =
        (atom("XdndDrop")?, atom("XdndFinished")?, atom("XdndSelection")?);
    let (copy, uri_list) = (atom("XdndActionCopy")?, atom("text/uri-list")?);
    conn.set_selection_owner(source, selection, x11rb::CURRENT_TIME).map_err(s)?;
    let tell = |kind: u32, body: [u32; 5]| -> Result<(), String> {
        let message = ClientMessageEvent::new(32, target, kind, body);
        conn.send_event(false, target, EventMask::NO_EVENT, message).map_err(s)?;
        conn.flush().map_err(s)
    };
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
    tell(enter, [source, 5 << 24, uri_list, 0, 0])?;
    tell(position, [source, 0, 0, x11rb::CURRENT_TIME, copy])?;
    loop {
        if let Event::ClientMessage(c) = next("XdndStatus")?
            && c.type_ == status
        {
            if c.data.as_data32()[1] & 1 == 0 {
                return Err("the target refused the drop".into());
            }
            break;
        }
    }
    tell(drop_msg, [source, 0, x11rb::CURRENT_TIME, 0, 0])?;
    loop {
        match next("request for the list or XdndFinished")? {
            Event::SelectionRequest(r) if r.selection == selection => {
                let given = if r.target == uri_list {
                    conn.change_property8(
                        PropMode::REPLACE,
                        r.requestor,
                        r.property,
                        uri_list,
                        uri.as_bytes(),
                    )
                    .map_err(s)?;
                    r.property
                } else {
                    x11rb::NONE
                };
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: r.time,
                    requestor: r.requestor,
                    selection,
                    target: r.target,
                    property: given,
                };
                conn.send_event(false, r.requestor, EventMask::NO_EVENT, notify).map_err(s)?;
                conn.flush().map_err(s)?;
            }
            Event::ClientMessage(c) if c.type_ == finished => {
                return if c.data.as_data32()[1] & 1 == 1 {
                    Ok(())
                } else {
                    Err("the target did not accept the drop".into())
                };
            }
            _ => {}
        }
    }
}
