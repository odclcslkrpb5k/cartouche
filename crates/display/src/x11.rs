//! The X11 startup path (docs/plan.md §4.1) and the first present (§4.2).
//!
//! Two ways to the first frame, chosen by whether a compositing manager owns `_NET_WM_CM_Sn`:
//! - with one: map at once with `_NET_WM_WINDOW_OPACITY` 0, so the window manager's framing
//!   overlaps the decode; then set the frame as the background, clear, and remove the opacity.
//!   M0b showed xfwm4 drawing an undrawn window's frame otherwise.
//! - without one: set the frame as the background first, then map, so the server paints the
//!   right pixels during the map itself (no opacity exists to hide anything).

use crate::layout::{ByteOrder, LayoutError, VisualFormat, layout_for};
use crate::shm::FrameMemory;
use cartouche_format::{PixelLayout, Size};
use std::fmt;
use std::time::{Duration, Instant};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::errors::{ConnectError, ConnectionError, ReplyError, ReplyOrIdError};
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::sync::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
    ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, ExposeEvent, Gravity, ImageOrder,
    Keycode, Keysym, PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        UTF8_STRING,
        _NET_SUPPORTED,
        _NET_CURRENT_DESKTOP,
        _NET_WORKAREA,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_ICON,
        _NET_WM_WINDOW_OPACITY,
        _NET_WM_BYPASS_COMPOSITOR,
        _NET_FRAME_EXTENTS,
        _NET_REQUEST_FRAME_EXTENTS,
        _NET_WM_SYNC_REQUEST,
        _NET_WM_SYNC_REQUEST_COUNTER,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        CLIPBOARD,
        TARGETS,
        INCR,
        CLIPBOARD_MANAGER,
        SAVE_TARGETS,
        CARTOUCHE_SAVE,
        IMAGE_PNG: b"image/png",
        CARTOUCHE_PASTE,
        XdndAware,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndSelection,
        XdndTypeList,
        XdndActionCopy,
        TEXT_URI_LIST: b"text/uri-list",
    }
}

/// The largest PNG sent in one property; a larger one goes by INCR, in pieces of this size
/// (ICCCM §2.7.2).
const INCR_CHUNK: usize = 256 << 10;

/// A request for the clipboard's contents (docs/plan.md §4.8), answered with
/// [`Display::answer_clipboard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardRequest {
    requestor: u32,
    target: u32,
    property: u32,
    time: u32,
    wants: Wanted,
}

/// What a clipboard request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// The formats offered.
    Targets,
    /// The image as a PNG.
    Png,
    /// Anything else, which is refused.
    Other,
}

impl ClipboardRequest {
    #[must_use]
    pub fn wants(&self) -> Wanted {
        self.wants
    }
}

/// A PNG being sent by INCR: to whom, where, and how much has gone.
#[derive(Debug)]
struct Incr {
    requestor: u32,
    property: u32,
    data: std::sync::Arc<[u8]>,
    sent: usize,
    /// The empty piece that ends the transfer has been written.
    ended: bool,
}

/// How long to wait for the window manager to answer `_NET_REQUEST_FRAME_EXTENTS` (M0b: it
/// answers in 0.8-1.0 ms on this host).
const EXTENTS_DEADLINE: Duration = Duration::from_millis(100);

/// How long the connection must be quiet before a sync request with no resize after it is
/// answered anyway.
const SYNC_QUIET: Duration = Duration::from_millis(30);

/// Decorations assumed when the window manager advertises `_NET_REQUEST_FRAME_EXTENTS` but does
/// not answer in time. They err large: a window planned a little small still fits the work area,
/// where one planned with no decorations would be pushed or resized after map (M2 flicker review).
/// Larger than xfwm4's default theme (5, 5, 29, 5, measured under Xvfb) and the common themes.
const ESTIMATED_EXTENTS: Extents = Extents { left: 16, right: 16, top: 48, bottom: 16 };

/// Where a window's decoration sizes came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtentsSource {
    /// The window manager answered `_NET_REQUEST_FRAME_EXTENTS`.
    Manager,
    /// It did not answer in time: [`ESTIMATED_EXTENTS`].
    Estimated,
    /// It does not support the request: none assumed.
    Unsupported,
}

impl ExtentsSource {
    /// A word for the timeline.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manager => "wm",
            Self::Estimated => "estimated",
            Self::Unsupported => "none",
        }
    }
}

#[derive(Debug)]
pub enum DisplayError {
    Connect(ConnectError),
    Connection(ConnectionError),
    Reply(ReplyError),
    Id(ReplyOrIdError),
    Layout(LayoutError),
    /// The server has no MIT-SHM, or refuses to attach a segment (ssh, VNC, another IPC
    /// namespace). The `put_image` fallback (docs/plan.md §4.1) arrives with M2.
    NoSharedMemory,
    Memory(rustix::io::Errno),
    /// The setup names a screen, depth or visual it does not describe.
    BadSetup,
    /// The frame offered for presenting is not the window's size (docs/plan.md §4.2).
    FrameSize {
        expected: usize,
        actual: usize,
    },
}

impl fmt::Display for DisplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(e) => write!(f, "cannot connect to the X server: {e}"),
            Self::Connection(e) => write!(f, "X connection failed: {e}"),
            Self::Reply(e) => write!(f, "X request failed: {e}"),
            Self::Id(e) => write!(f, "X request failed: {e}"),
            Self::Layout(e) => e.fmt(f),
            Self::NoSharedMemory => f.write_str("the X server offers no usable MIT-SHM"),
            Self::Memory(e) => write!(f, "cannot map frame memory: {e}"),
            Self::BadSetup => f.write_str("the X server's setup is inconsistent"),
            Self::FrameSize { expected, actual } => {
                write!(f, "frame is {actual} bytes, the window needs {expected}")
            }
        }
    }
}

impl std::error::Error for DisplayError {}

macro_rules! from_error {
    ($($t:ty => $v:ident),* $(,)?) => {
        $(impl From<$t> for DisplayError {
            fn from(e: $t) -> Self {
                Self::$v(e)
            }
        })*
    };
}
from_error!(
    ConnectError => Connect,
    ConnectionError => Connection,
    ReplyError => Reply,
    ReplyOrIdError => Id,
    LayoutError => Layout,
    rustix::io::Errno => Memory,
);

/// The window manager's decorations around the client: left, right, top, bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extents {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

/// What the user asked for through the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// The window manager's close (`WM_DELETE_WINDOW`).
    Close,
    /// The window's size changed (the latest of a burst); the frame on screen stays, centred,
    /// until the next present.
    Resized(Size),
    /// A double click without movement (docs/plan.md §4.5: fullscreen).
    DoubleClick,
    /// A mouse button pressed at a window position (4 and 5 are the wheel), with Ctrl or not.
    Press { button: u8, x: i32, y: i32, ctrl: bool },
    /// The pointer moved while button 1 was held (the latest of a burst).
    Drag { x: i32, y: i32 },
    /// A mouse button released.
    Release { button: u8 },
    /// A key, as its keysym with Shift and Lock applied (ICCCM's selection: `R` with Shift, `r`
    /// without), and whether Ctrl was held. The app decides what each means (docs/plan.md §4.5).
    Key { keysym: u32, ctrl: bool },
    /// Another program wants the clipboard's contents (we own it).
    ClipboardRequest(ClipboardRequest),
    /// Another program took the clipboard.
    ClipboardLost,
    /// The clipboard manager has taken a copy (after [`Display::hand_over_clipboard`]).
    ClipboardSaved,
    /// Files dropped on the window (XDND, docs/plan.md §4.8): the source's `text/uri-list`.
    Dropped(Vec<u8>),
}

/// A connection, with what the startup batch learnt about the screen.
#[derive(Debug)]
pub struct Display {
    conn: RustConnection,
    atoms: Atoms,
    root: u32,
    depth: u8,
    visual: u32,
    layout: PixelLayout,
    compositor: bool,
    supports_extents: bool,
    /// x, y, width, height of the current desktop's work area.
    work_area: (i32, i32, u32, u32),
    /// Batches of replies waited for before the window is mapped (a gated counter, plan §1).
    round_trips: u32,
    keymap: Option<Keymap>,
    has_sync: bool,
    /// The `_NET_WM_SYNC_REQUEST` counter, advertised at window creation (plan §4.2).
    sync_counter: Option<u32>,
    /// A sync request's value, to set once the frame for the resize it announced is drawn.
    pending_sync: Option<sync::Int64>,
    /// Events read ahead while coalescing resizes, handed out next.
    queued: std::collections::VecDeque<Event>,
    /// The graphics context frames are copied with, once the window exists.
    gc: Option<u32>,
    /// The last button-1 press: when and where, to tell a double click.
    last_click: Option<(Instant, i16, i16)>,
    /// The server time of the last key or button press: what taking the clipboard must name
    /// (ICCCM: not `CurrentTime`).
    last_time: u32,
    /// PNGs being sent by INCR.
    transfers: Vec<Incr>,
    /// A drag over the window: its source, and whether it offers a URI list (which is taken).
    drag: Option<(u32, bool)>,
    /// The margin colour as a pixel: the window's background after the first frame.
    margin_pixel: u32,
}

/// A window that exists, unmapped, and knows its decorations.
#[derive(Debug)]
pub struct Pending {
    window: u32,
    extents: Extents,
    extents_source: ExtentsSource,
}

impl Pending {
    /// Where its decoration sizes came from (for the timeline).
    #[must_use]
    pub fn extents_source(&self) -> ExtentsSource {
        self.extents_source
    }
}

/// How a pre-staged change of size is asked for.
#[derive(Clone, Copy)]
enum Resize {
    /// `_NET_WM_STATE_FULLSCREEN` on or off.
    Fullscreen(bool),
    /// A plain resize of the client window.
    Window,
}

/// A window with its frame pixmap.
#[derive(Debug)]
pub struct Shown {
    window: u32,
    pixmap: u32,
    segment: u32,
    size: Size,
    /// The presented frame: kept alive while the server may read it (Expose repaints).
    presented: Option<FrameMemory>,
    /// A frame being rendered for the next present: its pixmap, segment and size.
    staged: Option<(u32, u32, Size)>,
    /// The size of the frame on screen: it differs from `size` after a resize, until the next
    /// present, and is drawn centred meanwhile (bit gravity Center, plan §4.2).
    drawn: Size,
    /// The size a pre-staged fullscreen change will bring: its frame is already the background.
    awaiting: Option<Size>,
    /// A kept frame showing in place of `pixmap` (an animation played from the cache):
    /// Expose repaints from it.
    showing: Option<u32>,
    background: Background,
}

/// What the server paints where the window has no picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Background {
    /// The first frame, until the server has painted the window with it
    /// ([`Display::present_first`]): then the margin colour is due.
    FirstFrame,
    /// The margin colour, or a frame made ready for a resize, which sets the margin colour after.
    Other,
}

/// A presented frame kept on the server (an animation's frame cache, docs/plan.md §4.5): shown
/// again with one `CopyArea`. Give it back with [`Display::release`].
#[derive(Debug)]
pub struct Kept {
    pixmap: u32,
    size: Size,
}

impl Kept {
    /// The bytes it holds on the server (32 bits a pixel).
    #[must_use]
    pub fn bytes(&self) -> usize {
        usize::try_from(self.size.pixels()).unwrap_or(usize::MAX).saturating_mul(4)
    }
}

impl Shown {
    /// The window's size, as last planned.
    #[must_use]
    pub fn size(&self) -> Size {
        self.size
    }
}

impl Display {
    /// Connects and asks everything the first frame needs, in two pipelined batches.
    ///
    /// # Errors
    /// No server, an inconsistent setup, an unsupported visual, or no MIT-SHM.
    pub fn connect() -> Result<Self, DisplayError> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let setup = conn.setup();
        let screen = setup.roots.get(screen_num).ok_or(DisplayError::BadSetup)?;
        let (root, depth, visual) = (screen.root, screen.root_depth, screen.root_visual);
        let visual_type = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == depth)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.visual_id == visual)
            .ok_or(DisplayError::BadSetup)?;
        let bits_per_pixel = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .ok_or(DisplayError::BadSetup)?
            .bits_per_pixel;
        let byte_order = if setup.image_byte_order == ImageOrder::LSB_FIRST {
            ByteOrder::LsbFirst
        } else {
            ByteOrder::MsbFirst
        };
        let layout = layout_for(VisualFormat {
            depth,
            bits_per_pixel,
            red_mask: visual_type.red_mask,
            green_mask: visual_type.green_mask,
            blue_mask: visual_type.blue_mask,
            byte_order,
        })?;
        let screen_size = (u32::from(screen.width_in_pixels), u32::from(screen.height_in_pixels));

        // Batch 1: atoms, the compositor's selection name, MIT-SHM's presence.
        conn.prefetch_extension_information(shm::X11_EXTENSION_NAME)?;
        // Asked for in the same batch, so the sync counter costs no round trip of its own.
        conn.prefetch_extension_information(sync::X11_EXTENSION_NAME)?;
        // RandR too, so batch 2 can ask for the monitors without a lookup of its own.
        conn.prefetch_extension_information(x11rb::protocol::randr::X11_EXTENSION_NAME)?;
        let atoms_cookie = Atoms::new(&conn)?;
        let cm_name = format!("_NET_WM_CM_S{screen_num}");
        let cm_cookie = conn.intern_atom(false, cm_name.as_bytes())?;
        let atoms = atoms_cookie.reply()?;
        let cm_atom = cm_cookie.reply()?.atom;
        if conn.extension_information(shm::X11_EXTENSION_NAME)?.is_none() {
            return Err(DisplayError::NoSharedMemory);
        }

        // Batch 2: the compositor, what the window manager supports, the work area.
        let owner = conn.get_selection_owner(cm_atom)?;
        let supported =
            conn.get_property(false, root, atoms._NET_SUPPORTED, AtomEnum::ATOM, 0, 1024)?;
        let desktop =
            conn.get_property(false, root, atoms._NET_CURRENT_DESKTOP, AtomEnum::CARDINAL, 0, 1)?;
        let area =
            conn.get_property(false, root, atoms._NET_WORKAREA, AtomEnum::CARDINAL, 0, 4096)?;
        // The monitor under the pointer: where the window manager will place the window (by
        // the owner's placement_mode=mouse, and xfwm4's other modes alike), so the window is
        // sized for it, not for the work area of every monitor together.
        let pointer = conn.query_pointer(root)?;
        let monitors = conn
            .extension_information(x11rb::protocol::randr::X11_EXTENSION_NAME)?
            .map(|_| conn.randr_get_monitors(root, true))
            .transpose()?;
        let compositor = owner.reply()?.owner != x11rb::NONE;
        let supported: Vec<u32> =
            supported.reply()?.value32().map(Iterator::collect).unwrap_or_default();
        let desktop = desktop.reply()?.value32().and_then(|mut v| v.next()).unwrap_or(0);
        let area: Vec<u32> = area.reply()?.value32().map(Iterator::collect).unwrap_or_default();
        let pointer = pointer.reply().ok().map(|p| (i32::from(p.root_x), i32::from(p.root_y)));
        let monitors: Vec<(i32, i32, u32, u32)> = monitors
            .and_then(|c| c.reply().ok())
            .map(|r| {
                r.monitors
                    .iter()
                    .map(|m| {
                        (i32::from(m.x), i32::from(m.y), u32::from(m.width), u32::from(m.height))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let work_area = on_monitor(work_area_of(&area, desktop, screen_size), &monitors, pointer);
        let has_sync = conn.extension_information(sync::X11_EXTENSION_NAME)?.is_some();

        Ok(Self {
            conn,
            atoms,
            root,
            depth,
            visual,
            layout,
            compositor,
            supports_extents: supported.contains(&atoms._NET_REQUEST_FRAME_EXTENTS),
            work_area,
            round_trips: 2,
            keymap: None,
            has_sync,
            sync_counter: None,
            pending_sync: None,
            queued: std::collections::VecDeque::new(),
            gc: None,
            last_click: None,
            margin_pixel: 0,
            last_time: x11rb::CURRENT_TIME,
            transfers: Vec::new(),
            drag: None,
        })
    }

    #[must_use]
    pub fn layout(&self) -> PixelLayout {
        self.layout
    }

    /// Whether a compositing manager is running (it decides the path to the first frame).
    #[must_use]
    pub fn has_compositor(&self) -> bool {
        self.compositor
    }

    #[must_use]
    pub fn round_trips(&self) -> u32 {
        self.round_trips
    }

    /// Creates the window, unmapped, and asks the window manager for its decorations.
    ///
    /// # Errors
    /// The connection fails.
    pub fn prepare(&mut self, title: &str, icon: &[u32]) -> Result<Pending, DisplayError> {
        let window = self.conn.generate_id()?;
        let aux = CreateWindowAux::new()
            .background_pixmap(x11rb::NONE)
            .border_pixel(0)
            .bit_gravity(Gravity::CENTER)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::STRUCTURE_NOTIFY
                    | EventMask::PROPERTY_CHANGE
                    | EventMask::KEY_PRESS
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::BUTTON1_MOTION,
            );
        self.conn.create_window(
            self.depth,
            window,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            self.visual,
            &aux,
        )?;
        let a = self.atoms;
        self.set_title(window, title)?;
        // The sync counter (plan §4.2): xfwm4 paces its interactive resize by it. Created here,
        // before map, so the window manager sees it when it manages the window.
        let mut protocols = vec![a.WM_DELETE_WINDOW];
        if self.has_sync {
            let counter = self.conn.generate_id()?;
            self.conn.sync_create_counter(counter, sync::Int64 { hi: 0, lo: 0 })?;
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                a._NET_WM_SYNC_REQUEST_COUNTER,
                AtomEnum::CARDINAL,
                &[counter],
            )?;
            protocols.push(a._NET_WM_SYNC_REQUEST);
            self.sync_counter = Some(counter);
        }
        self.conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"cartouche\0Cartouche\0",
        )?;
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &protocols,
        )?;
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a._NET_WM_PID,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )?;
        // A drop target, XDND version 5 (docs/plan.md §4.8).
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a.XdndAware,
            AtomEnum::ATOM,
            &[5],
        )?;
        // The icon, in the same batch: no round trip on the way to the first frame.
        if !icon.is_empty() {
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                a._NET_WM_ICON,
                AtomEnum::CARDINAL,
                icon,
            )?;
        }
        // 2: keep compositing even in fullscreen (docs/plan.md §4.2; xfwm4 unredirects otherwise).
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            a._NET_WM_BYPASS_COMPOSITOR,
            AtomEnum::CARDINAL,
            &[2],
        )?;
        let (extents, extents_source) = if self.supports_extents {
            match self.request_extents(window)? {
                Some(e) => (e, ExtentsSource::Manager),
                None => (ESTIMATED_EXTENTS, ExtentsSource::Estimated),
            }
        } else {
            (Extents::default(), ExtentsSource::Unsupported)
        };
        Ok(Pending { window, extents, extents_source })
    }

    /// The decorations the window manager reports, or `None` if it does not answer in time.
    fn request_extents(&mut self, window: u32) -> Result<Option<Extents>, DisplayError> {
        let a = self.atoms;
        let ev = ClientMessageEvent::new(32, window, a._NET_REQUEST_FRAME_EXTENTS, [0u32; 5]);
        self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
            ev,
        )?;
        self.conn.flush()?;
        let deadline = Instant::now() + EXTENTS_DEADLINE;
        loop {
            while let Some(event) = self.conn.poll_for_event()? {
                if let Event::PropertyNotify(p) = event
                    && p.window == window
                    && p.atom == a._NET_FRAME_EXTENTS
                {
                    self.round_trips = self.round_trips.saturating_add(1);
                    let reply = self
                        .conn
                        .get_property(
                            false,
                            window,
                            a._NET_FRAME_EXTENTS,
                            AtomEnum::CARDINAL,
                            0,
                            4,
                        )?
                        .reply()?;
                    let v: Vec<u32> = reply.value32().map(Iterator::collect).unwrap_or_default();
                    return Ok(match v.as_slice() {
                        [left, right, top, bottom, ..] => {
                            Some(Extents { left: *left, right: *right, top: *top, bottom: *bottom })
                        }
                        _ => None,
                    });
                }
            }
            let now = Instant::now();
            if now >= deadline {
                // The window manager advertised the request but did not answer: the caller
                // assumes decorations that err large, and the timeline records it.
                return Ok(None);
            }
            wait_readable(&self.conn, deadline - now)?;
        }
    }

    /// The largest client size that fits the work area beside `pending`'s decorations; `None`
    /// if the decorations leave no room at all.
    #[must_use]
    pub fn client_area(&self, pending: &Pending) -> Option<Size> {
        let (_, _, w, h) = self.work_area;
        let e = pending.extents;
        Size::new(
            w.saturating_sub(e.left.saturating_add(e.right)),
            h.saturating_sub(e.top.saturating_add(e.bottom)),
        )
    }

    /// Sizes and places the window, creates its frame pixmap in shared memory, and (with a
    /// compositor) maps it hidden. Returns the frame memory for the renderer to fill.
    ///
    /// # Errors
    /// The connection fails, or the shared segment cannot be made or attached.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "typestate: taking the pending window by value means it is shown once"
    )]
    pub fn show(
        &mut self,
        pending: Pending,
        size: Size,
    ) -> Result<(Shown, FrameMemory), DisplayError> {
        let window = pending.window;
        let (ax, ay, aw, ah) = self.work_area;
        let e = pending.extents;
        // Centred in the work area on the pointer's monitor, decorations included: where the
        // window goes with no window manager. With one, it places the window (USPosition is not
        // set, below).
        let outer_w = size.width().saturating_add(e.left).saturating_add(e.right);
        let outer_h = size.height().saturating_add(e.top).saturating_add(e.bottom);
        let x = ax.saturating_add(i32::try_from(aw.saturating_sub(outer_w) / 2).unwrap_or(0));
        let y = ay.saturating_add(i32::try_from(ah.saturating_sub(outer_h) / 2).unwrap_or(0));
        self.conn.configure_window(
            window,
            &ConfigureWindowAux::new().x(x).y(y).width(size.width()).height(size.height()),
        )?;
        // WM_NORMAL_HINTS: a user-specified size (USSize), so the window manager does not resize
        // the window (docs/plan.md §4.1); no position flag, so it places the window by its own
        // policy (owner, 2026-12-16: USPosition overrode xfwm4's placement under the mouse).
        let mut hints = [0u32; 18];
        if let Some(flags) = hints.get_mut(0) {
            *flags = 2;
        }
        for (slot, value) in hints.iter_mut().skip(1).zip([
            x.cast_unsigned(),
            y.cast_unsigned(),
            size.width(),
            size.height(),
        ]) {
            *slot = value;
        }
        self.conn.change_property32(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        )?;

        let len = usize::try_from(size.pixels())
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or(DisplayError::FrameSize { expected: usize::MAX, actual: 0 })?;
        let (memory, fd) = FrameMemory::new(len)?;
        let segment = self.conn.generate_id()?;
        self.conn.shm_attach_fd(segment, fd, false)?;
        let pixmap = self.conn.generate_id()?;
        let (w16, h16) = (
            u16::try_from(size.width()).map_err(|_e| DisplayError::BadSetup)?,
            u16::try_from(size.height()).map_err(|_e| DisplayError::BadSetup)?,
        );
        self.conn.shm_create_pixmap(pixmap, window, w16, h16, self.depth, segment, 0)?;

        if self.compositor {
            self.conn.change_property32(
                PropMode::REPLACE,
                window,
                self.atoms._NET_WM_WINDOW_OPACITY,
                AtomEnum::CARDINAL,
                &[0],
            )?;
            self.conn.map_window(window)?;
        }
        self.conn.flush()?;
        Ok((
            Shown {
                window,
                pixmap,
                segment,
                size,
                presented: None,
                staged: None,
                drawn: size,
                awaiting: None,
                showing: None,
                background: Background::Other,
            },
            memory,
        ))
    }

    /// Puts the first frame on screen: its pixmap becomes the window's background, so the
    /// server itself paints it now and on every later Expose.
    ///
    /// # Errors
    /// [`DisplayError::FrameSize`] if `frame` is not this window's size (nothing is shown); or
    /// the connection fails.
    pub fn present_first(
        &mut self,
        shown: &mut Shown,
        frame: FrameMemory,
        margin: [u8; 3],
    ) -> Result<(), DisplayError> {
        let expected = usize::try_from(shown.size.pixels()).unwrap_or(usize::MAX).saturating_mul(4);
        if frame.len() != expected {
            return Err(DisplayError::FrameSize { expected, actual: frame.len() });
        }
        let background = ChangeWindowAttributesAux::new().background_pixmap(shown.pixmap);
        self.conn.change_window_attributes(shown.window, &background)?;
        if self.compositor {
            self.conn.clear_area(false, shown.window, 0, 0, 0, 0)?;
            self.conn.delete_property(shown.window, self.atoms._NET_WM_WINDOW_OPACITY)?;
        } else {
            self.conn.map_window(shown.window)?;
        }
        // Once the window has been painted the background is the margin colour, and later frames
        // are copied in: a resize then fills new area with that colour (bit gravity Center keeps
        // the old picture centred), never a tiled copy of the image (plan §4.2). The window keeps
        // its pixels; Expose repaints copy them from the retained pixmap (a repaint, not a
        // present). Not here: the window manager puts the window on screen when it gets to it,
        // and the server paints it then, with the background of that moment. Changed here, it was
        // the bare margin colour until the repaint (2026-12-26).
        let [r, g, b] = margin;
        let pixel = u32::from_le_bytes(self.layout.encode(r, g, b));
        self.margin_pixel = pixel;
        shown.background = Background::FirstFrame;
        let gc = self.conn.generate_id()?;
        self.conn.create_gc(gc, shown.window, &CreateGCAux::new().graphics_exposures(0))?;
        self.gc = Some(gc);
        self.conn.flush()?;
        shown.presented = Some(frame);
        shown.showing = None;
        Ok(())
    }

    /// Makes the margin colour the window's background, if its first frame still is.
    fn settle_background(&mut self, shown: &mut Shown) -> Result<(), DisplayError> {
        if std::mem::replace(&mut shown.background, Background::Other) == Background::FirstFrame {
            let colour = ChangeWindowAttributesAux::new().background_pixel(self.margin_pixel);
            self.conn.change_window_attributes(shown.window, &colour)?;
            self.conn.flush()?;
        }
        Ok(())
    }

    /// The pointer's position in the window, if it is inside it (zoom about the pointer).
    ///
    /// # Errors
    /// The connection fails.
    pub fn pointer(&mut self, shown: &Shown) -> Result<Option<(i32, i32)>, DisplayError> {
        let p = self.conn.query_pointer(shown.window)?.reply()?;
        let (x, y) = (i32::from(p.win_x), i32::from(p.win_y));
        let inside = p.same_screen
            && (0..i32::try_from(shown.size.width()).unwrap_or(i32::MAX)).contains(&x)
            && (0..i32::try_from(shown.size.height()).unwrap_or(i32::MAX)).contains(&y);
        Ok(inside.then_some((x, y)))
    }

    /// The size of the monitor the window is on (the `RandR` monitor holding its centre), the
    /// whole screen if `RandR` says nothing: what fullscreen will be (plan §4.2).
    ///
    /// # Errors
    /// The connection fails.
    pub fn monitor_size(&mut self, shown: &Shown) -> Result<Size, DisplayError> {
        let at = self.conn.translate_coordinates(shown.window, self.root, 0, 0)?.reply()?;
        let half = |v: u32| i32::try_from(v / 2).unwrap_or(0);
        let (cx, cy) = (
            i32::from(at.dst_x) + half(shown.size.width()),
            i32::from(at.dst_y) + half(shown.size.height()),
        );
        let monitors =
            self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok());
        let found = monitors.iter().flat_map(|m| m.monitors.iter()).find(|m| {
            let (x, y) = (i32::from(m.x), i32::from(m.y));
            (x..x + i32::from(m.width)).contains(&cx) && (y..y + i32::from(m.height)).contains(&cy)
        });
        let size = if let Some(m) = found {
            Size::new(u32::from(m.width), u32::from(m.height))
        } else {
            let screen = self.conn.setup().roots.iter().find(|r| r.root == self.root);
            screen.and_then(|r| {
                Size::new(u32::from(r.width_in_pixels), u32::from(r.height_in_pixels))
            })
        };
        size.ok_or(DisplayError::BadSetup)
    }

    /// Pre-stages fullscreen or leaving it (plan §4.2): `frame`, rendered at the size the window
    /// is about to have, becomes its background with forget gravity, so the server paints the
    /// resized window with it inside the resize itself; then the window manager is asked. The
    /// frame is the window's from here; the next resize to `size` needs no render.
    ///
    /// # Errors
    /// [`DisplayError::FrameSize`] if `frame` is not `size` or nothing was staged at `size`; or
    /// the connection fails.
    pub fn present_fullscreen(
        &mut self,
        shown: &mut Shown,
        frame: FrameMemory,
        size: Size,
        on: bool,
    ) -> Result<(), DisplayError> {
        self.present_resizing(shown, frame, size, Resize::Fullscreen(on))
    }

    /// Pre-stages a resize of the window to `size` (tiling, docs/plan.md §4.5), as
    /// [`Display::present_fullscreen`] does fullscreen: `frame` becomes the background before the
    /// window is resized. If the window manager grants another size, the next event is
    /// `Resized` with it, and the background (tiled from the window's corner by the server)
    /// shows until that is drawn.
    ///
    /// # Errors
    /// As [`Display::present_fullscreen`].
    pub fn present_resized(
        &mut self,
        shown: &mut Shown,
        frame: FrameMemory,
        size: Size,
    ) -> Result<(), DisplayError> {
        self.present_resizing(shown, frame, size, Resize::Window)
    }

    /// The shared body of the pre-staged changes of size.
    fn present_resizing(
        &mut self,
        shown: &mut Shown,
        frame: FrameMemory,
        size: Size,
        how: Resize,
    ) -> Result<(), DisplayError> {
        let expected = usize::try_from(size.pixels()).unwrap_or(usize::MAX).saturating_mul(4);
        let staged = shown.staged.take().filter(|s| frame.len() == expected && s.2 == size);
        let Some((pixmap, segment, _)) = staged else {
            return Err(DisplayError::FrameSize { expected, actual: frame.len() });
        };
        let staging = ChangeWindowAttributesAux::new()
            .background_pixmap(pixmap)
            .bit_gravity(Gravity::BIT_FORGET);
        self.conn.change_window_attributes(shown.window, &staging)?;
        // This background stays until the resize has happened, which sets the margin colour.
        shown.background = Background::Other;
        match how {
            Resize::Fullscreen(on) => {
                let a = self.atoms;
                // _NET_WM_STATE: 1 adds, 0 removes; source 1 is a normal application.
                let message = ClientMessageEvent::new(
                    32,
                    shown.window,
                    a._NET_WM_STATE,
                    [u32::from(on), a._NET_WM_STATE_FULLSCREEN, 0, 1, 0],
                );
                self.conn.send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
                    message,
                )?;
            }
            Resize::Window => {
                let aux = ConfigureWindowAux::new().width(size.width()).height(size.height());
                self.conn.configure_window(shown.window, &aux)?;
            }
        }
        self.conn.free_pixmap(shown.pixmap)?;
        self.conn.shm_detach(shown.segment)?;
        self.conn.flush()?;
        shown.pixmap = pixmap;
        shown.segment = segment;
        shown.drawn = size;
        shown.presented = Some(frame);
        shown.showing = None;
        shown.awaiting = Some(size);
        Ok(())
    }

    /// A fresh frame of the shown window's size, for the next [`Display::present`]: its own memfd,
    /// segment and pixmap, so nothing the server or compositor may still read is ever written
    /// (docs/plan.md §4.2; Eliminate: a new buffer each time instead of reuse rules). A frame
    /// staged earlier and never presented is released first.
    ///
    /// # Errors
    /// The shared segment cannot be made or attached, or the connection fails.
    pub fn stage(&mut self, shown: &mut Shown) -> Result<FrameMemory, DisplayError> {
        let size = shown.size;
        self.stage_at(shown, size)
    }

    /// As [`Display::stage`], for a frame of `size`: the size the window is about to have
    /// (fullscreen, plan §4.2).
    ///
    /// # Errors
    /// As [`Display::stage`].
    pub fn stage_at(&mut self, shown: &mut Shown, size: Size) -> Result<FrameMemory, DisplayError> {
        if let Some((pixmap, segment, _)) = shown.staged.take() {
            self.conn.free_pixmap(pixmap)?;
            self.conn.shm_detach(segment)?;
        }
        let len = usize::try_from(size.pixels())
            .ok()
            .and_then(|p| p.checked_mul(4))
            .ok_or(DisplayError::FrameSize { expected: usize::MAX, actual: 0 })?;
        let (memory, fd) = FrameMemory::new(len)?;
        let segment = self.conn.generate_id()?;
        self.conn.shm_attach_fd(segment, fd, false)?;
        let pixmap = self.conn.generate_id()?;
        let (w16, h16) = (
            u16::try_from(size.width()).map_err(|_e| DisplayError::BadSetup)?,
            u16::try_from(size.height()).map_err(|_e| DisplayError::BadSetup)?,
        );
        self.conn.shm_create_pixmap(pixmap, shown.window, w16, h16, self.depth, segment, 0)?;
        shown.staged = Some((pixmap, segment, size));
        Ok(memory)
    }

    /// Whether the window manager has the window maximized on either axis or fullscreen: then
    /// a request for another size is refused, so the caller draws in place instead.
    ///
    /// # Errors
    /// The connection fails.
    pub fn size_is_managed(&mut self, shown: &Shown) -> Result<bool, DisplayError> {
        let a = self.atoms;
        let reply = self
            .conn
            .get_property(false, shown.window, a._NET_WM_STATE, AtomEnum::ATOM, 0, 32)?
            .reply()?;
        let held = [
            a._NET_WM_STATE_MAXIMIZED_VERT,
            a._NET_WM_STATE_MAXIMIZED_HORZ,
            a._NET_WM_STATE_FULLSCREEN,
        ];
        Ok(reply.value32().is_some_and(|mut states| states.any(|s| held.contains(&s))))
    }

    /// Takes the clipboard (docs/plan.md §4.8): one `SetSelectionOwner`, at the last key or
    /// button press's time. Whether it was taken (the server may refuse a stale time).
    ///
    /// # Errors
    /// The connection fails.
    pub fn own_clipboard(&mut self, shown: &Shown) -> Result<bool, DisplayError> {
        let a = self.atoms;
        self.conn.set_selection_owner(shown.window, a.CLIPBOARD, self.last_time)?;
        let owner = self.conn.get_selection_owner(a.CLIPBOARD)?.reply()?.owner;
        Ok(owner == shown.window)
    }

    /// Answers a clipboard request: the formats offered, the PNG (`png`), or a refusal (no PNG,
    /// or a format not offered). A PNG over [`INCR_CHUNK`] goes by INCR, piece by piece as the
    /// requestor takes each.
    ///
    /// # Errors
    /// The connection fails.
    pub fn answer_clipboard(
        &mut self,
        request: ClipboardRequest,
        png: Option<std::sync::Arc<[u8]>>,
    ) -> Result<(), DisplayError> {
        let a = self.atoms;
        let (to, prop) = (request.requestor, request.property);
        let given = match (request.wants, png) {
            (Wanted::Targets, _) => {
                self.conn.change_property32(
                    PropMode::REPLACE,
                    to,
                    prop,
                    AtomEnum::ATOM,
                    &[a.TARGETS, a.IMAGE_PNG],
                )?;
                prop
            }
            (Wanted::Png, Some(data)) if data.len() <= INCR_CHUNK => {
                self.conn.change_property8(PropMode::REPLACE, to, prop, a.IMAGE_PNG, &data)?;
                prop
            }
            (Wanted::Png, Some(data)) => {
                // INCR: the size first; each piece once the requestor deletes the last.
                let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
                let watch = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
                self.conn.change_window_attributes(to, &watch)?;
                self.conn.change_property32(PropMode::REPLACE, to, prop, a.INCR, &[size])?;
                self.transfers.push(Incr {
                    requestor: to,
                    property: prop,
                    data,
                    sent: 0,
                    ended: false,
                });
                prop
            }
            (Wanted::Png, None) | (Wanted::Other, _) => x11rb::NONE,
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: to,
            selection: a.CLIPBOARD,
            target: request.target,
            property: given,
        };
        self.conn.send_event(false, to, EventMask::NO_EVENT, notify)?;
        self.conn.flush()?;
        Ok(())
    }

    /// The clipboard's events (docs/plan.md §4.8): a request, the clipboard lost, the manager's
    /// copy taken; and INCR pieces taken, handled here with nothing for the app. Every other
    /// event goes on to the caller.
    #[expect(clippy::wildcard_enum_match_arm, reason = "only the selection events are ours")]
    fn clipboard_event(
        &mut self,
        shown: &Shown,
        event: &Event,
    ) -> Result<Option<UiEvent>, DisplayError> {
        let a = self.atoms;
        Ok(match event {
            Event::SelectionRequest(r) if r.owner == shown.window && r.selection == a.CLIPBOARD => {
                let wants = if r.target == a.TARGETS {
                    Wanted::Targets
                } else if r.target == a.IMAGE_PNG {
                    Wanted::Png
                } else {
                    Wanted::Other
                };
                // An obsolete client names no property: the target serves (ICCCM §2.2).
                let property = if r.property == x11rb::NONE { r.target } else { r.property };
                Some(UiEvent::ClipboardRequest(ClipboardRequest {
                    requestor: r.requestor,
                    target: r.target,
                    property,
                    time: r.time,
                    wants,
                }))
            }
            Event::SelectionClear(c) if c.owner == shown.window && c.selection == a.CLIPBOARD => {
                self.transfers.clear();
                Some(UiEvent::ClipboardLost)
            }
            Event::SelectionNotify(n)
                if n.requestor == shown.window && n.selection == a.CLIPBOARD_MANAGER =>
            {
                Some(UiEvent::ClipboardSaved)
            }
            Event::PropertyNotify(p) if p.state == Property::DELETE => {
                self.next_piece(p.window, p.atom)?;
                None
            }
            Event::ClientMessage(c) if c.window == shown.window && c.format == 32 => {
                self.xdnd(shown, c.type_, c.data.as_data32())?
            }
            _ => None,
        })
    }

    /// One XDND message from a drag source (protocol version 5): Enter notes the source and
    /// whether it offers `text/uri-list`; Position is answered with a status that accepts a copy
    /// of a URI list; Drop fetches the list and says it is finished. Anything else is not ours.
    fn xdnd(
        &mut self,
        shown: &Shown,
        kind: u32,
        data: [u32; 5],
    ) -> Result<Option<UiEvent>, DisplayError> {
        let a = self.atoms;
        let [source, flags, third, fourth, fifth] = data;
        let tell =
            |display: &mut Self, to: u32, kind: u32, body: [u32; 5]| -> Result<(), DisplayError> {
                let message = ClientMessageEvent::new(32, to, kind, body);
                display.conn.send_event(false, to, EventMask::NO_EVENT, message)?;
                display.conn.flush()?;
                Ok(())
            };
        if kind == a.XdndEnter {
            // More than three types: the full list is the source's XdndTypeList.
            let types: Vec<u32> = if flags & 1 == 1 {
                let reply = self
                    .conn
                    .get_property(false, source, a.XdndTypeList, AtomEnum::ATOM, 0, 256)?
                    .reply()?;
                reply.value32().into_iter().flatten().collect()
            } else {
                vec![third, fourth, fifth]
            };
            self.drag = Some((source, types.contains(&a.TEXT_URI_LIST)));
        } else if kind == a.XdndPosition {
            let accept = self.drag.is_some_and(|(s, ok)| s == source && ok);
            let action = if accept { a.XdndActionCopy } else { x11rb::NONE };
            tell(self, source, a.XdndStatus, [shown.window, u32::from(accept), 0, 0, action])?;
        } else if kind == a.XdndLeave {
            self.drag = None;
        } else if kind == a.XdndDrop {
            let accept = self.drag.take().is_some_and(|(s, ok)| s == source && ok);
            // A drop's time is its third word; the list is small, but data from outside all
            // the same (1 MiB, 5 s).
            let list = if accept {
                let deadline = Instant::now() + Duration::from_secs(5);
                self.fetch_selection(
                    shown.window,
                    a.XdndSelection,
                    third,
                    "text/uri-list",
                    deadline,
                    1 << 20,
                )?
            } else {
                None
            };
            let done = list.is_some();
            let action = if done { a.XdndActionCopy } else { x11rb::NONE };
            tell(self, source, a.XdndFinished, [shown.window, u32::from(done), action, 0, 0])?;
            return Ok(list.map(UiEvent::Dropped));
        }
        Ok(None)
    }

    /// The next INCR piece, if `window`'s `property` is a transfer the requestor has just taken
    /// a piece of; the empty piece ends it.
    fn next_piece(&mut self, window: u32, property: u32) -> Result<(), DisplayError> {
        let Some(at) =
            self.transfers.iter().position(|t| t.requestor == window && t.property == property)
        else {
            return Ok(());
        };
        let png = self.atoms.IMAGE_PNG;
        let done = match self.transfers.get_mut(at) {
            Some(t) if t.ended => true,
            Some(t) => {
                let end = t.sent.saturating_add(INCR_CHUNK).min(t.data.len());
                let piece = t.data.get(t.sent..end).unwrap_or_default();
                self.conn.change_property8(PropMode::REPLACE, window, property, png, piece)?;
                t.ended = piece.is_empty();
                t.sent = end;
                false
            }
            None => false,
        };
        if done {
            self.transfers.remove(at);
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Asks the clipboard manager, if one runs, to take a copy before the window closes (ICCCM's
    /// `SAVE_TARGETS`); it then asks for the contents like any requestor, and
    /// [`UiEvent::ClipboardSaved`] says it has them. Whether a manager was asked.
    ///
    /// # Errors
    /// The connection fails.
    pub fn hand_over_clipboard(&mut self, shown: &Shown) -> Result<bool, DisplayError> {
        let a = self.atoms;
        if self.conn.get_selection_owner(a.CLIPBOARD_MANAGER)?.reply()?.owner == x11rb::NONE {
            return Ok(false);
        }
        self.conn.convert_selection(
            shown.window,
            a.CLIPBOARD_MANAGER,
            a.SAVE_TARGETS,
            a.CARTOUCHE_SAVE,
            self.last_time,
        )?;
        self.conn.flush()?;
        Ok(true)
    }

    /// The formats the clipboard's owner offers (its `TARGETS`, as names), asked by `shown`'s
    /// window; none if there is no owner, it refuses, or it does not answer by `deadline`.
    ///
    /// # Errors
    /// The connection fails.
    pub fn clipboard_targets(
        &mut self,
        shown: &Shown,
        deadline: Instant,
    ) -> Result<Vec<String>, DisplayError> {
        self.targets_for(shown.window, deadline)
    }

    /// The clipboard's contents as `target` (a MIME type), asked by `shown`'s window: whole, by
    /// INCR if the owner sends it so, at most `max` bytes (more is refused, as data from outside,
    /// docs/plan.md §4.8), by `deadline`; `None` if refused, too large or too slow.
    ///
    /// # Errors
    /// The connection fails.
    pub fn clipboard_fetch(
        &mut self,
        shown: &Shown,
        target: &str,
        deadline: Instant,
        max: usize,
    ) -> Result<Option<Vec<u8>>, DisplayError> {
        self.fetch_for(shown.window, target, deadline, max)
    }

    /// The first of `accept` (MIME types, in order of preference) that the clipboard offers, and
    /// its contents, through a connection and hidden window of their own (`--from-clipboard`,
    /// before any window is shown). `None` if no owner offers any of them.
    ///
    /// # Errors
    /// No server, or the connection fails.
    pub fn paste_before_showing(
        accept: &[&str],
        deadline: Instant,
        max: usize,
    ) -> Result<Option<(String, Vec<u8>)>, DisplayError> {
        let mut display = Self::connect()?;
        let window = display.conn.generate_id()?;
        display.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            display.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        let offered = display.targets_for(window, deadline)?;
        let Some(target) = accept.iter().find(|a| offered.iter().any(|o| o == *a)) else {
            return Ok(None);
        };
        Ok(display
            .fetch_for(window, target, deadline, max)?
            .map(|data| ((*target).to_owned(), data)))
    }

    fn targets_for(&mut self, window: u32, deadline: Instant) -> Result<Vec<String>, DisplayError> {
        let a = self.atoms;
        if !self.convert(window, a.CLIPBOARD, self.last_time, a.TARGETS, deadline)? {
            return Ok(Vec::new());
        }
        let reply = self
            .conn
            .get_property(true, window, a.CARTOUCHE_PASTE, AtomEnum::ATOM, 0, 1024)?
            .reply()?;
        let mut names = Vec::new();
        for atom in reply.value32().into_iter().flatten() {
            let name = self.conn.get_atom_name(atom)?.reply()?.name;
            names.push(String::from_utf8_lossy(&name).into_owned());
        }
        Ok(names)
    }

    fn fetch_for(
        &mut self,
        window: u32,
        target: &str,
        deadline: Instant,
        max: usize,
    ) -> Result<Option<Vec<u8>>, DisplayError> {
        let (clipboard, time) = (self.atoms.CLIPBOARD, self.last_time);
        self.fetch_selection(window, clipboard, time, target, deadline, max)
    }

    /// `selection`'s contents as `target`, into `window`, whole or by INCR, at most `max` bytes,
    /// by `deadline` (the clipboard's paste, and a drop's `XdndSelection`).
    fn fetch_selection(
        &mut self,
        window: u32,
        selection: u32,
        time: u32,
        target: &str,
        deadline: Instant,
        max: usize,
    ) -> Result<Option<Vec<u8>>, DisplayError> {
        let a = self.atoms;
        // The time allowed is for each answer, not the whole transfer: a large INCR paste from
        // a busy owner takes longer and is still progressing (owner deadline, docs/plan.md §4.8;
        // M8: a 6.8 MB paste overran 5 s in all under host load).
        let patience = deadline.saturating_duration_since(Instant::now());
        let wanted = self.conn.intern_atom(false, target.as_bytes())?.reply()?.atom;
        if !self.convert(window, selection, time, wanted, deadline)? {
            return Ok(None);
        }
        // In 32-bit units: one more than `max` allows, so an over-long answer shows.
        let units = u32::try_from(max / 4 + 1).unwrap_or(u32::MAX);
        let first = self
            .conn
            .get_property(true, window, a.CARTOUCHE_PASTE, AtomEnum::ANY, 0, units)?
            .reply()?;
        if first.type_ != a.INCR {
            let whole = first.bytes_after == 0 && first.value.len() <= max;
            return Ok(whole.then_some(first.value));
        }
        // INCR (ICCCM §2.7.2): each piece arrives as a new value, taken by deleting it; the
        // empty piece ends it.
        let mut data = Vec::new();
        loop {
            let piece = |e: &Event| {
                matches!(e, Event::PropertyNotify(p)
                    if p.window == window && p.atom == a.CARTOUCHE_PASTE && p.state == Property::NEW_VALUE)
            };
            if self.await_event(Instant::now() + patience, piece)?.is_none() {
                return Ok(None);
            }
            let part = self
                .conn
                .get_property(true, window, a.CARTOUCHE_PASTE, AtomEnum::ANY, 0, units)?
                .reply()?;
            if part.value.is_empty() {
                return Ok(Some(data));
            }
            data.extend_from_slice(&part.value);
            if data.len() > max {
                return Ok(None);
            }
        }
    }

    /// Asks `selection`'s owner for `target` into `window`'s paste property; whether it was
    /// given by `deadline`.
    fn convert(
        &mut self,
        window: u32,
        selection: u32,
        time: u32,
        target: u32,
        deadline: Instant,
    ) -> Result<bool, DisplayError> {
        let a = self.atoms;
        self.conn.convert_selection(window, selection, target, a.CARTOUCHE_PASTE, time)?;
        self.conn.flush()?;
        let answer = |e: &Event| matches!(e, Event::SelectionNotify(n) if n.requestor == window && n.selection == selection);
        Ok(match self.await_event(deadline, answer)? {
            Some(Event::SelectionNotify(n)) => n.property != x11rb::NONE,
            _ => false,
        })
    }

    /// The first event `want` accepts, by `deadline`; every other event that arrives meanwhile is
    /// set aside, in order, for the event loop.
    fn await_event(
        &mut self,
        deadline: Instant,
        want: impl Fn(&Event) -> bool,
    ) -> Result<Option<Event>, DisplayError> {
        let mut aside = Vec::new();
        let found = loop {
            if let Some(event) = self.conn.poll_for_event()? {
                if want(&event) {
                    break Some(event);
                }
                aside.push(event);
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                break None;
            }
            wait_readable(&self.conn, deadline - now)?;
        };
        self.queued.extend(aside);
        Ok(found)
    }

    /// Keeps a copy of the frame showing, on the server, to show again later.
    ///
    /// # Errors
    /// The connection fails, or nothing has been presented yet.
    pub fn keep(&mut self, shown: &Shown) -> Result<Kept, DisplayError> {
        let gc = self.gc.ok_or(DisplayError::BadSetup)?;
        let size = shown.drawn;
        let w = u16::try_from(size.width()).map_err(|_e| DisplayError::BadSetup)?;
        let h = u16::try_from(size.height()).map_err(|_e| DisplayError::BadSetup)?;
        let pixmap = self.conn.generate_id()?;
        self.conn.create_pixmap(self.depth, pixmap, shown.window, w, h)?;
        let from = shown.showing.unwrap_or(shown.pixmap);
        self.conn.copy_area(from, pixmap, gc, 0, 0, 0, 0, w, h)?;
        Ok(Kept { pixmap, size })
    }

    /// Shows a kept frame, whole, in one `CopyArea` (and answers a pending sync request).
    ///
    /// # Errors
    /// [`DisplayError::FrameSize`] if it was kept at another window size; or the connection
    /// fails.
    pub fn present_kept(&mut self, shown: &mut Shown, kept: &Kept) -> Result<(), DisplayError> {
        if kept.size != shown.size {
            return Err(DisplayError::FrameSize { expected: 0, actual: kept.bytes() });
        }
        let gc = self.gc.ok_or(DisplayError::BadSetup)?;
        let w = u16::try_from(kept.size.width()).unwrap_or(u16::MAX);
        let h = u16::try_from(kept.size.height()).unwrap_or(u16::MAX);
        self.conn.copy_area(kept.pixmap, shown.window, gc, 0, 0, 0, 0, w, h)?;
        self.answer_sync()?;
        self.conn.flush()?;
        shown.showing = Some(kept.pixmap);
        shown.drawn = kept.size;
        Ok(())
    }

    /// Gives a kept frame back. If it is showing, it is first copied into the window's own
    /// pixmap, so a repaint never shows a frame it has left.
    ///
    /// # Errors
    /// The connection fails.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "typestate: taking the kept frame by value means it is released once"
    )]
    pub fn release(&mut self, shown: &mut Shown, kept: Kept) -> Result<(), DisplayError> {
        if shown.showing == Some(kept.pixmap) {
            let gc = self.gc.ok_or(DisplayError::BadSetup)?;
            let w = u16::try_from(kept.size.width()).unwrap_or(u16::MAX);
            let h = u16::try_from(kept.size.height()).unwrap_or(u16::MAX);
            self.conn.copy_area(kept.pixmap, shown.pixmap, gc, 0, 0, 0, 0, w, h)?;
            shown.showing = None;
        }
        self.conn.free_pixmap(kept.pixmap)?;
        Ok(())
    }

    /// Stages a frame rendered elsewhere (a prefetch, docs/plan.md §4.5): `server_fd` is the
    /// memfd [`FrameMemory::new`] gave with it, now shared with the server, for the next
    /// [`Display::present`] at `size`. A frame staged earlier and never presented is released.
    ///
    /// # Errors
    /// The connection fails, or `size` does not fit the protocol.
    pub fn stage_ready(
        &mut self,
        shown: &mut Shown,
        size: Size,
        server_fd: rustix::fd::OwnedFd,
    ) -> Result<(), DisplayError> {
        if let Some((pixmap, segment, _)) = shown.staged.take() {
            self.conn.free_pixmap(pixmap)?;
            self.conn.shm_detach(segment)?;
        }
        let segment = self.conn.generate_id()?;
        self.conn.shm_attach_fd(segment, server_fd, false)?;
        let pixmap = self.conn.generate_id()?;
        let (w16, h16) = (
            u16::try_from(size.width()).map_err(|_e| DisplayError::BadSetup)?,
            u16::try_from(size.height()).map_err(|_e| DisplayError::BadSetup)?,
        );
        self.conn.shm_create_pixmap(pixmap, shown.window, w16, h16, self.depth, segment, 0)?;
        shown.staged = Some((pixmap, segment, size));
        Ok(())
    }

    /// Shows a frame made by [`Display::stage`], whole, in one `CopyArea`, then releases the
    /// frame it replaces and answers a pending sync request (the frame for that resize is now
    /// drawn). The caller sets any new title first, so a picture never shows under a title
    /// about to change.
    ///
    /// # Errors
    /// [`DisplayError::FrameSize`] if `frame` is not this window's size or nothing was staged
    /// (nothing is shown); or the connection fails.
    pub fn present(&mut self, shown: &mut Shown, frame: FrameMemory) -> Result<(), DisplayError> {
        let expected = usize::try_from(shown.size.pixels()).unwrap_or(usize::MAX).saturating_mul(4);
        let staged = shown.staged.take().filter(|s| frame.len() == expected && s.2 == shown.size);
        let Some((pixmap, segment, size)) = staged else {
            return Err(DisplayError::FrameSize { expected, actual: frame.len() });
        };
        let gc = self.gc.ok_or(DisplayError::BadSetup)?;
        let w = u16::try_from(size.width()).unwrap_or(u16::MAX);
        let h = u16::try_from(size.height()).unwrap_or(u16::MAX);
        self.conn.copy_area(pixmap, shown.window, gc, 0, 0, 0, 0, w, h)?;
        self.conn.free_pixmap(shown.pixmap)?;
        self.conn.shm_detach(shown.segment)?;
        self.answer_sync()?;
        self.conn.flush()?;
        shown.pixmap = pixmap;
        shown.segment = segment;
        shown.drawn = size;
        shown.presented = Some(frame);
        shown.showing = None;
        Ok(())
    }

    /// Sets a pending window's final title, once the plan is known (before it is mapped).
    ///
    /// # Errors
    /// The connection fails.
    pub fn rename_pending(&mut self, pending: &Pending, title: &str) -> Result<(), DisplayError> {
        self.set_title(pending.window, title)
    }

    /// Changes a shown window's title (an error found after the window exists, docs/plan.md
    /// §4.6).
    ///
    /// # Errors
    /// The connection fails.
    pub fn retitle(&mut self, shown: &Shown, title: &str) -> Result<(), DisplayError> {
        self.set_title(shown.window, title)?;
        self.conn.flush()?;
        Ok(())
    }

    fn set_title(&mut self, window: u32, title: &str) -> Result<(), DisplayError> {
        let a = self.atoms;
        // ICCCM's WM_NAME is Latin-1 (STRING); _NET_WM_NAME carries the UTF-8 original.
        let latin1: Vec<u8> = title.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect();
        self.conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            &latin1,
        )?;
        self.conn.change_property8(
            PropMode::REPLACE,
            window,
            a._NET_WM_NAME,
            a.UTF8_STRING,
            title.as_bytes(),
        )?;
        Ok(())
    }

    /// The next thing the user asked for. Blocks.
    ///
    /// # Errors
    /// The connection fails.
    pub fn next_event(&mut self, shown: &mut Shown) -> Result<UiEvent, DisplayError> {
        loop {
            if let Some(event) = self.next_ui_event(shown, None)? {
                return Ok(event);
            }
        }
    }

    /// The next thing the user asked for, or `None` if nothing came within `quiet`.
    ///
    /// # Errors
    /// The connection fails.
    pub fn next_event_within(
        &mut self,
        shown: &mut Shown,
        quiet: Duration,
    ) -> Result<Option<UiEvent>, DisplayError> {
        self.next_ui_event(shown, Some(Instant::now() + quiet))
    }

    /// Handles events until one means something to the app, or `deadline` passes.
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "x11rb's Event has about a hundred variants; the ones not named need nothing"
    )]
    fn next_ui_event(
        &mut self,
        shown: &mut Shown,
        deadline: Option<Instant>,
    ) -> Result<Option<UiEvent>, DisplayError> {
        loop {
            let Some(event) = self.read_event(deadline)? else { return Ok(None) };
            if let Some(ui) = self.clipboard_event(shown, &event)? {
                return Ok(Some(ui));
            }
            match event {
                Event::KeyPress(k) => {
                    self.last_time = k.time;
                    let state = u16::from(k.state);
                    let (shift, lock, ctrl) = (state & 1 != 0, state & 2 != 0, state & 4 != 0);
                    let keysym = self.keysym(k.detail, shift, lock)?;
                    if keysym != 0 {
                        return Ok(Some(UiEvent::Key { keysym, ctrl }));
                    }
                }
                Event::ClientMessage(c)
                    if c.window == shown.window && c.type_ == self.atoms.WM_PROTOCOLS =>
                {
                    let data = c.data.as_data32();
                    if data.first() == Some(&self.atoms.WM_DELETE_WINDOW) {
                        return Ok(Some(UiEvent::Close));
                    }
                    if data.first() == Some(&self.atoms._NET_WM_SYNC_REQUEST) {
                        // Set once the frame for the resize it announces is drawn, or when the
                        // connection goes quiet if none follows (plan §4.2).
                        let lo = data.get(2).copied().unwrap_or(0);
                        let hi = data.get(3).copied().unwrap_or(0);
                        self.pending_sync = Some(sync::Int64 { hi: hi.cast_signed(), lo });
                    }
                }
                Event::ConfigureNotify(c) if c.window == shown.window => {
                    // Only the latest of a burst counts: a drag sends many.
                    let mut size = Size::new(u32::from(c.width), u32::from(c.height));
                    while let Some(next) = self.conn.poll_for_event()? {
                        match next {
                            Event::ConfigureNotify(n) if n.window == shown.window => {
                                size = Size::new(u32::from(n.width), u32::from(n.height));
                            }
                            other => self.queued.push_back(other),
                        }
                    }
                    if let Some(awaited) = shown.awaiting.take() {
                        // The pre-staged change happened (or another): back to the margin colour
                        // and centre gravity for later resizes. Its frame is already shown.
                        let normal = ChangeWindowAttributesAux::new()
                            .background_pixel(self.margin_pixel)
                            .bit_gravity(Gravity::CENTER);
                        self.conn.change_window_attributes(shown.window, &normal)?;
                        if size == Some(awaited) {
                            shown.size = awaited;
                            self.answer_sync()?;
                            continue;
                        }
                    }
                    if let Some(size) = size.filter(|s| *s != shown.size) {
                        self.settle_background(shown)?;
                        shown.size = size;
                        return Ok(Some(UiEvent::Resized(size)));
                    }
                    // A move, or the same size: nothing to draw for any pending sync request.
                    self.answer_sync()?;
                }
                Event::Expose(e) if e.window == shown.window => self.repaint(shown, &e)?,
                Event::ButtonPress(b) if b.event == shown.window => {
                    self.last_time = b.time;
                    let ctrl = u16::from(b.state) & 4 != 0;
                    if b.detail == 1 {
                        // Two presses within 400 ms, 3 pixels of each other: a double click.
                        let now = Instant::now();
                        let double = self.last_click.is_some_and(|(t, x, y)| {
                            now.duration_since(t) <= Duration::from_millis(400)
                                && (b.event_x - x).abs() <= 3
                                && (b.event_y - y).abs() <= 3
                        });
                        self.last_click =
                            if double { None } else { Some((now, b.event_x, b.event_y)) };
                        if double {
                            return Ok(Some(UiEvent::DoubleClick));
                        }
                    }
                    let (x, y) = (i32::from(b.event_x), i32::from(b.event_y));
                    return Ok(Some(UiEvent::Press { button: b.detail, x, y, ctrl }));
                }
                Event::ButtonRelease(b) if b.event == shown.window => {
                    return Ok(Some(UiEvent::Release { button: b.detail }));
                }
                Event::MotionNotify(m) if m.event == shown.window => {
                    // Only the latest position of a burst counts.
                    let (mut x, mut y) = (i32::from(m.event_x), i32::from(m.event_y));
                    while let Some(next) = self.conn.poll_for_event()? {
                        match next {
                            Event::MotionNotify(n) if n.event == shown.window => {
                                (x, y) = (i32::from(n.event_x), i32::from(n.event_y));
                            }
                            other => {
                                self.queued.push_back(other);
                                break;
                            }
                        }
                    }
                    return Ok(Some(UiEvent::Drag { x, y }));
                }
                Event::MappingNotify(_) => self.keymap = None,
                _ => {}
            }
        }
    }

    /// The next event: one read ahead first, then the connection, until `deadline`. A pending
    /// sync request is answered when the connection has been quiet for [`SYNC_QUIET`].
    fn read_event(&mut self, deadline: Option<Instant>) -> Result<Option<Event>, DisplayError> {
        loop {
            if let Some(event) = self.queued.pop_front() {
                return Ok(Some(event));
            }
            if let Some(event) = self.conn.poll_for_event()? {
                return Ok(Some(event));
            }
            let now = Instant::now();
            let quiet = self.pending_sync.map(|_| now + SYNC_QUIET);
            let wake = match (deadline, quiet) {
                (Some(d), Some(q)) => Some(d.min(q)),
                (d, q) => d.or(q),
            };
            let Some(at) = wake else { return Ok(Some(self.conn.wait_for_event()?)) };
            if at > now {
                wait_readable(&self.conn, at - now)?;
                if let Some(event) = self.conn.poll_for_event()? {
                    return Ok(Some(event));
                }
            }
            // Quiet until `at`: a pending sync request is answered; a passed deadline ends.
            self.answer_sync()?;
            if deadline.is_some_and(|d| d <= Instant::now()) {
                return Ok(None);
            }
        }
    }

    /// Sets the sync counter to the pending request's value, if any.
    fn answer_sync(&mut self) -> Result<(), DisplayError> {
        if let (Some(counter), Some(value)) = (self.sync_counter, self.pending_sync.take()) {
            self.conn.sync_set_counter(counter, value)?;
            self.conn.flush()?;
        }
        Ok(())
    }

    /// Repaints an exposed area from the frame on screen, centred in the window. The server has
    /// painted the window by then, so its first frame need not be the background any more.
    fn repaint(&mut self, shown: &mut Shown, e: &ExposeEvent) -> Result<(), DisplayError> {
        self.settle_background(shown)?;
        let Some(gc) = self.gc else { return Ok(()) };
        let offset = |window: u32, drawn: u32| {
            i32::try_from(window).unwrap_or(0).saturating_sub(i32::try_from(drawn).unwrap_or(0)) / 2
        };
        let ox = offset(shown.size.width(), shown.drawn.width());
        let oy = offset(shown.size.height(), shown.drawn.height());
        let src = |at: u16, off: i32| i16::try_from(i32::from(at).saturating_sub(off)).unwrap_or(0);
        let dst = |at: u16| i16::try_from(at).unwrap_or(i16::MAX);
        let (sx, sy, dx, dy) = (src(e.x, ox), src(e.y, oy), dst(e.x), dst(e.y));
        let from = shown.showing.unwrap_or(shown.pixmap);
        self.conn.copy_area(from, shown.window, gc, sx, sy, dx, dy, e.width, e.height)?;
        self.conn.flush()?;
        Ok(())
    }

    fn keysym(
        &mut self,
        keycode: Keycode,
        shift: bool,
        lock: bool,
    ) -> Result<Keysym, DisplayError> {
        if self.keymap.is_none() {
            let setup = self.conn.setup();
            let (min, max) = (setup.min_keycode, setup.max_keycode);
            let count = max.saturating_sub(min).saturating_add(1);
            let reply = self.conn.get_keyboard_mapping(min, count)?.reply()?;
            self.keymap =
                Some(Keymap { min, per: reply.keysyms_per_keycode, keysyms: reply.keysyms });
        }
        Ok(self.keymap.as_ref().map_or(0, |m| m.select(keycode, shift, lock)))
    }
}

#[derive(Debug)]
struct Keymap {
    min: Keycode,
    per: u8,
    keysyms: Vec<Keysym>,
}

impl Keymap {
    /// The keysym of `keycode` under ICCCM's rules for group 1: the second keysym with Shift
    /// (the first if there is no second), and Lock (or Shift) upper-casing a Latin letter that
    /// has no shifted keysym of its own. 0 (`NoSymbol`) if there is none.
    fn select(&self, keycode: Keycode, shift: bool, lock: bool) -> Keysym {
        let index =
            usize::from(keycode.saturating_sub(self.min)).saturating_mul(usize::from(self.per));
        let first = self.keysyms.get(index).copied().unwrap_or(0);
        let second = self
            .keysyms
            .get(index.saturating_add(1))
            .copied()
            .filter(|_| self.per >= 2)
            .unwrap_or(0);
        let lower = u32::from(b'a')..=u32::from(b'z');
        let upper = |k: Keysym| if lower.contains(&k) { k.saturating_sub(32) } else { k };
        match (shift, lock, second) {
            (true, _, 0) | (false, true, _) => upper(first),
            (true, _, s) => s,
            (false, false, _) => first,
        }
    }
}

/// The part of `work_area` on the monitor holding `pointer` (each rectangle x, y, w, h): the
/// work area alone when there is no pointer, no such monitor, or nothing in common. The work
/// area spans every monitor, so on two the window would otherwise be sized, and centred, for
/// both (owner, 2026-12-16).
fn on_monitor(
    work_area: (i32, i32, u32, u32),
    monitors: &[(i32, i32, u32, u32)],
    pointer: Option<(i32, i32)>,
) -> (i32, i32, u32, u32) {
    let end = |at: i32, len: u32| i64::from(at) + i64::from(len);
    let Some((px, py)) = pointer else { return work_area };
    let Some(&(mx, my, mw, mh)) = monitors.iter().find(|&&(x, y, w, h)| {
        (i64::from(x)..end(x, w)).contains(&i64::from(px))
            && (i64::from(y)..end(y, h)).contains(&i64::from(py))
    }) else {
        return work_area;
    };
    let (ax, ay, aw, ah) = work_area;
    let (x0, y0) = (ax.max(mx), ay.max(my));
    let (x1, y1) = (end(ax, aw).min(end(mx, mw)), end(ay, ah).min(end(my, mh)));
    let w = u32::try_from(x1 - i64::from(x0)).ok().filter(|w| *w > 0);
    let h = u32::try_from(y1 - i64::from(y0)).ok().filter(|h| *h > 0);
    match (w, h) {
        (Some(w), Some(h)) => (x0, y0, w, h),
        _ => work_area,
    }
}

/// The current desktop's work area from `_NET_WORKAREA` (x, y, w, h per desktop), or the whole
/// screen when the window manager publishes none.
fn work_area_of(area: &[u32], desktop: u32, screen: (u32, u32)) -> (i32, i32, u32, u32) {
    let start = usize::try_from(desktop).ok().and_then(|d| d.checked_mul(4));
    let entry = start.and_then(|s| area.get(s..s.checked_add(4)?)).or_else(|| area.get(0..4));
    match entry {
        Some([x, y, w, h]) if *w > 0 && *h > 0 => {
            (i32::try_from(*x).unwrap_or(0), i32::try_from(*y).unwrap_or(0), *w, *h)
        }
        _ => (0, 0, screen.0, screen.1),
    }
}

fn wait_readable(conn: &RustConnection, timeout: Duration) -> Result<(), DisplayError> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::os::fd::AsFd as _;
    let fd = conn.stream().as_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let timeout = Timespec::try_from(timeout).ok();
    poll(&mut fds, timeout.as_ref()).map_err(DisplayError::Memory)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::work_area_of;

    #[test]
    fn the_work_area_is_cut_to_the_monitor_under_the_pointer() {
        // Two 1920x1080 monitors side by side; a panel takes the top 30 rows of both.
        let monitors = [(0, 0, 1920, 1080), (1920, 0, 1920, 1080)];
        let area = (0, 30, 3840, 1050);
        assert_eq!(super::on_monitor(area, &monitors, Some((2500, 500))), (1920, 30, 1920, 1050));
        assert_eq!(super::on_monitor(area, &monitors, Some((10, 10))), (0, 30, 1920, 1050));
        // The last pixel of the first monitor is on it; the next is on the second.
        assert_eq!(super::on_monitor(area, &monitors, Some((1919, 0))).0, 0);
        assert_eq!(super::on_monitor(area, &monitors, Some((1920, 0))).0, 1920);
        // No pointer, no monitor under it, or nothing in common: the work area as it is.
        assert_eq!(super::on_monitor(area, &monitors, None), area);
        assert_eq!(super::on_monitor(area, &monitors, Some((5000, 10))), area);
        assert_eq!(super::on_monitor(area, &[], Some((10, 10))), area);
        assert_eq!(
            super::on_monitor((0, 0, 100, 100), &[(200, 0, 50, 50)], Some((210, 10))),
            (0, 0, 100, 100)
        );
        // A monitor left of and above the origin.
        let left = [(-1280, -200, 1280, 1024), (0, 0, 1920, 1080)];
        assert_eq!(
            super::on_monitor((-1280, -200, 3200, 1280), &left, Some((-5, 0))),
            (-1280, -200, 1280, 1024)
        );
    }

    #[test]
    fn keysyms_follow_shift_and_lock() {
        use super::Keymap;
        // Keycode 10: r / R; keycode 11: only "1" (no shifted keysym); keycode 12: only "q".
        let map = Keymap { min: 10, per: 2, keysyms: vec![0x72, 0x52, 0x31, 0, 0x71, 0] };
        assert_eq!(map.select(10, false, false), 0x72);
        assert_eq!(map.select(10, true, false), 0x52, "Shift picks the second keysym");
        assert_eq!(map.select(10, false, true), 0x52, "Lock upper-cases a letter");
        assert_eq!(map.select(11, true, false), 0x31, "no second keysym: the first, not a letter");
        assert_eq!(map.select(12, true, false), 0x51, "no second keysym: a letter is upper-cased");
        assert_eq!(map.select(99, false, false), 0, "an unmapped keycode is NoSymbol");
    }

    #[test]
    fn the_current_desktops_work_area_is_used() {
        let area = [0, 33, 1920, 1047, 0, 0, 1000, 800];
        assert_eq!(work_area_of(&area, 0, (1920, 1080)), (0, 33, 1920, 1047));
        assert_eq!(work_area_of(&area, 1, (1920, 1080)), (0, 0, 1000, 800));
    }

    #[test]
    fn a_missing_or_short_entry_falls_back() {
        assert_eq!(work_area_of(&[0, 33, 1920, 1047], 5, (1920, 1080)), (0, 33, 1920, 1047));
        assert_eq!(work_area_of(&[], 0, (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(work_area_of(&[0, 0, 0, 0], 0, (640, 480)), (0, 0, 640, 480));
    }
}
