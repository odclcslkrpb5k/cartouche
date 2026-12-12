// Spike S1/M0b: a toolkit-free X11 image window, with startup variants, timed from --t0.
//
// spike-x11 --t0 NS --variant V (--raw PATH W H | --image PATH)
//           [--jpeg auto|zune|jdec] [--filter lanczos3|box|bilinear] [--hold-ms N] [--sync-early]
//           [--no-extents]
// Variants:
//   naive        background_pixel white, put_image to the window after Expose (a plant)
//   expose       background None, map at once, upload to a pixmap, CopyArea on Expose
//   bgpixmap     render first, upload to a pixmap, set background_pixmap, then map
//   opacity      as expose, with _NET_WM_WINDOW_OPACITY 0 until drawn
//   shmbg        map at once with opacity 0; worker renders into an SHM pixmap; then
//                background_pixmap + ClearArea, opacity removed (plan draft 3, compositor path)
//   shmbg-premap worker renders into an SHM pixmap; background_pixmap set; then map
//                (plan draft 3, no-compositor path)
// Prints one line to stdout: `timeline k=us ...` (microseconds since --t0).

mod pipeline;

use std::sync::mpsc;
use std::time::Duration;
use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::sync::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        _NET_WM_NAME,
        UTF8_STRING,
        _NET_WM_WINDOW_OPACITY,
        _NET_WORKAREA,
        _NET_FRAME_EXTENTS,
        _NET_REQUEST_FRAME_EXTENTS,
        _NET_WM_PID,
        _NET_WM_SYNC_REQUEST,
        _NET_WM_SYNC_REQUEST_COUNTER,
    }
}

fn now_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

struct Timeline {
    t0: u64,
    marks: Vec<(&'static str, u64)>,
}
impl Timeline {
    fn mark(&mut self, k: &'static str) {
        self.marks.push((k, now_ns().saturating_sub(self.t0) / 1000));
    }
    fn kv(&mut self, k: &'static str, v: u64) {
        self.marks.push((k, v));
    }
    fn print(&self) {
        let s: Vec<String> = self.marks.iter().map(|(k, v)| format!("{k}={v}")).collect();
        println!("timeline {}", s.join(" "));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Variant {
    Naive,
    Expose,
    BgPixmap,
    Opacity,
    ShmBg,
    ShmBgPremap,
}
impl Variant {
    fn shm(self) -> bool {
        matches!(self, Self::ShmBg | Self::ShmBgPremap)
    }
}

enum Src {
    Raw(String, u32, u32),
    Image(String),
}

struct Info {
    w: u32,
    h: u32,
    orient: u8,
}

/// A destination the worker writes BGRX into: an SHM mapping (spike-grade raw pointer).
#[derive(Clone, Copy)]
struct Dst {
    ptr: usize,
    len: usize,
}

struct Target {
    w: u32,
    h: u32,
    dst: Option<Dst>,
}

struct Rendered {
    px: Vec<u8>, // empty when written into SHM
    w: u32,
    h: u32,
    t: Option<pipeline::TimingsV2>,
    read_us: u64,
    work_us: u64,
}

fn main() {
    let t_main = now_ns();
    let mut args = std::env::args().skip(1);
    let mut t0 = t_main;
    let mut variant = Variant::Expose;
    let mut src = None;
    let mut jpeg = pipeline::JpegChoice::Jdec;
    let mut filter = pipeline::Filter::Lanczos3;
    let mut hold_ms = 400u64;
    let mut sync_early = false;
    let mut want_extents = true;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--t0" => t0 = args.next().unwrap().parse().unwrap(),
            "--variant" => {
                variant = match args.next().unwrap().as_str() {
                    "naive" => Variant::Naive,
                    "expose" => Variant::Expose,
                    "bgpixmap" => Variant::BgPixmap,
                    "opacity" => Variant::Opacity,
                    "shmbg" => Variant::ShmBg,
                    "shmbg-premap" => Variant::ShmBgPremap,
                    v => panic!("variant {v}"),
                }
            }
            "--raw" => {
                let p = args.next().unwrap();
                let w = args.next().unwrap().parse().unwrap();
                let h = args.next().unwrap().parse().unwrap();
                src = Some(Src::Raw(p, w, h));
            }
            "--image" => src = Some(Src::Image(args.next().unwrap())),
            "--jpeg" => jpeg = pipeline::JpegChoice::parse(&args.next().unwrap()).unwrap(),
            "--filter" => filter = pipeline::Filter::parse(&args.next().unwrap()).unwrap(),
            "--hold-ms" => hold_ms = args.next().unwrap().parse().unwrap(),
            "--sync-early" => sync_early = true,
            "--no-extents" => want_extents = false,
            a => panic!("arg {a}"),
        }
    }
    let src = src.expect("--raw or --image");
    let mut tl = Timeline { t0, marks: vec![("main", (t_main - t0) / 1000)] };
    let is_image = matches!(src, Src::Image(_));

    // Worker: read, probe -> Info; wait for the Target; render into it -> Rendered.
    let (info_tx, info_rx) = mpsc::channel::<Info>();
    let (target_tx, target_rx) = mpsc::channel::<Target>();
    let (done_tx, done_rx) = mpsc::channel::<Rendered>();
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let (data, raw, info, kind) = match src {
            Src::Raw(p, w, h) => (std::fs::read(p).unwrap(), true, Info { w, h, orient: 1 }, None),
            Src::Image(p) => {
                let data = std::fs::read(p).unwrap();
                let kind = pipeline::sniff(&data).expect("unknown format");
                let (w, h, orient) = pipeline::probe(kind, &data).unwrap();
                (data, false, Info { w, h, orient }, Some(kind))
            }
        };
        let read_us = t.elapsed().as_micros() as u64;
        let orient = info.orient;
        info_tx.send(info).unwrap();
        let tg = target_rx.recv().unwrap();
        let tw0 = std::time::Instant::now();
        // SAFETY (spike): the mapping outlives the process's use of it; only this thread writes.
        let mut shm_slice = tg.dst.map(|d| unsafe { std::slice::from_raw_parts_mut(d.ptr as *mut u8, d.len) });
        let mut own = Vec::new();
        let out: &mut [u8] = match shm_slice.as_deref_mut() {
            Some(s) => s,
            None => {
                own = vec![0u8; tg.w as usize * tg.h as usize * 4];
                &mut own
            }
        };
        let t2 = if raw {
            out.copy_from_slice(&data);
            None
        } else {
            Some(pipeline::render_into(kind.unwrap(), &data, orient, tg.w, tg.h, jpeg, filter, out).unwrap())
        };
        let work_us = tw0.elapsed().as_micros() as u64;
        done_tx.send(Rendered { px: own, w: tg.w, h: tg.h, t: t2, read_us, work_us }).unwrap();
    });

    let (conn, screen_num) = x11rb::connect(None).expect("connect");
    let screen = conn.setup().roots[screen_num].clone();
    // One pipelined batch: atoms and the work area.
    let atoms_c = Atoms::new(&conn).unwrap();
    let atoms = atoms_c.reply().unwrap();
    let workarea: Vec<u32> = conn
        .get_property(false, screen.root, atoms._NET_WORKAREA, AtomEnum::CARDINAL, 0, 4)
        .unwrap()
        .reply()
        .unwrap()
        .value32()
        .map(|i| i.collect())
        .unwrap_or_default();
    tl.mark("conn");

    let info = info_rx.recv().unwrap();
    tl.mark("info");

    let win = conn.generate_id().unwrap();
    let mut aux = CreateWindowAux::new()
        .border_pixel(0)
        .event_mask(EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS);
    aux = if variant == Variant::Naive {
        aux.background_pixel(screen.white_pixel)
    } else {
        aux.background_pixmap(x11rb::NONE)
    };
    let (ow, oh) = pipeline::oriented(info.w, info.h, info.orient);
    conn.create_window(
        screen.root_depth,
        win,
        screen.root,
        0,
        0,
        100,
        100,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &aux,
    )
    .unwrap();
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"cartouche-spike").unwrap();
    conn.change_property8(PropMode::REPLACE, win, atoms._NET_WM_NAME, atoms.UTF8_STRING, b"cartouche-spike").unwrap();
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"cartouche\0Cartouche\0").unwrap();
    conn.change_property32(PropMode::REPLACE, win, atoms._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()]).unwrap();
    let counter = if sync_early {
        let c = conn.generate_id().unwrap();
        conn.sync_create_counter(c, x11rb::protocol::sync::Int64 { hi: 0, lo: 0 }).unwrap();
        conn.change_property32(PropMode::REPLACE, win, atoms._NET_WM_SYNC_REQUEST_COUNTER, AtomEnum::CARDINAL, &[c])
            .unwrap();
        conn.change_property32(
            PropMode::REPLACE,
            win,
            atoms.WM_PROTOCOLS,
            AtomEnum::ATOM,
            &[atoms.WM_DELETE_WINDOW, atoms._NET_WM_SYNC_REQUEST],
        )
        .unwrap();
        Some(c)
    } else {
        conn.change_property32(PropMode::REPLACE, win, atoms.WM_PROTOCOLS, AtomEnum::ATOM, &[atoms.WM_DELETE_WINDOW])
            .unwrap();
        None
    };

    // Window size: raw = exact; image = fit to workarea minus frame extents (asked of the WM).
    let (tw, th) = if is_image {
        let mut ext = [0u32; 4];
        if want_extents {
            let ev = ClientMessageEvent::new(32, win, atoms._NET_REQUEST_FRAME_EXTENTS, [0u32; 5]);
            conn.send_event(false, screen.root, EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT, ev)
                .unwrap();
            conn.flush().unwrap();
            let deadline = now_ns() + 200_000_000;
            'w: while now_ns() < deadline {
                while let Some(e) = conn.poll_for_event().unwrap() {
                    if let Event::PropertyNotify(p) = e
                        && p.atom == atoms._NET_FRAME_EXTENTS
                    {
                        let r = conn
                            .get_property(false, win, atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL, 0, 4)
                            .unwrap()
                            .reply()
                            .unwrap();
                        if let Some(v) = r.value32() {
                            for (i, x) in v.enumerate().take(4) {
                                ext[i] = x;
                            }
                        }
                        break 'w;
                    }
                }
                std::thread::sleep(Duration::from_micros(100));
            }
        } else {
            ext = [1, 1, 28, 1]; // xfwm4's default theme, measured
        }
        tl.mark("extents");
        let (bw, bh) = match workarea.as_slice() {
            [_, _, w, h, ..] => (*w, *h),
            _ => (u32::from(screen.width_in_pixels), u32::from(screen.height_in_pixels)),
        };
        pipeline::fit(ow, oh, bw.saturating_sub(ext[0] + ext[1]), bh.saturating_sub(ext[2] + ext[3]))
    } else {
        (info.w, info.h)
    };
    conn.configure_window(win, &ConfigureWindowAux::new().width(tw).height(th)).unwrap();
    let mut hints = [0u32; 18];
    hints[0] = 1 << 3; // PSize
    hints[3] = tw;
    hints[4] = th;
    conn.change_property32(PropMode::REPLACE, win, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints)
        .unwrap();

    let gc = conn.generate_id().unwrap();
    conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0)).unwrap();
    let pix = conn.generate_id().unwrap();

    // SHM pixmap, created before the worker renders so it writes straight into it.
    let mut dst = None;
    if variant.shm() {
        let len = tw as usize * th as usize * 4;
        let fd = rustix::fs::memfd_create("cartouche-frame", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, len as u64).unwrap();
        // SAFETY (spike): fresh memfd of `len` bytes, mapped shared, never unmapped.
        let ptr = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                rustix::mm::ProtFlags::READ | rustix::mm::ProtFlags::WRITE,
                rustix::mm::MapFlags::SHARED,
                &fd,
                0,
            )
            .unwrap()
        };
        let seg = conn.generate_id().unwrap();
        conn.shm_attach_fd(seg, fd, false).unwrap();
        conn.shm_create_pixmap(pix, win, tw as u16, th as u16, screen.root_depth, seg, 0).unwrap();
        dst = Some(Dst { ptr: ptr as usize, len });
        tl.mark("shm");
    }
    target_tx.send(Target { w: tw, h: th, dst }).unwrap();

    let upload = |conn: &RustConnection, drawable: u32, r: &Rendered| {
        let stride = r.w as usize * 4;
        let max = conn.maximum_request_bytes().saturating_sub(64);
        let rows_per = (max / stride).max(1);
        let mut y = 0usize;
        while y < r.h as usize {
            let n = rows_per.min(r.h as usize - y);
            conn.put_image(
                ImageFormat::Z_PIXMAP,
                drawable,
                gc,
                r.w as u16,
                n as u16,
                0,
                y as i16,
                0,
                screen.root_depth,
                &r.px[y * stride..(y + n) * stride],
            )
            .unwrap();
            y += n;
        }
    };
    let roundtrip = |conn: &RustConnection| {
        conn.get_input_focus().unwrap().reply().unwrap();
    };
    let sync_value: std::cell::Cell<Option<x11rb::protocol::sync::Int64>> = std::cell::Cell::new(None);
    let mut exposed = false;
    let handle = |e: Event, exposed: &mut bool, tl: &mut Timeline| match e {
        Event::Expose(_) if !*exposed => {
            *exposed = true;
            tl.mark("expose");
        }
        Event::ClientMessage(c) if c.type_ == atoms.WM_PROTOCOLS => {
            let d = c.data.as_data32();
            if d[0] == atoms._NET_WM_SYNC_REQUEST {
                sync_value.set(Some(x11rb::protocol::sync::Int64 { lo: d[2], hi: d[3] as i32 }));
                tl.mark("syncreq");
            }
        }
        _ => {}
    };
    let set_opacity0 = |conn: &RustConnection| {
        conn.change_property32(PropMode::REPLACE, win, atoms._NET_WM_WINDOW_OPACITY, AtomEnum::CARDINAL, &[0])
            .unwrap();
    };

    let r: Rendered;
    match variant {
        Variant::BgPixmap => {
            r = done_rx.recv().unwrap();
            tl.mark("rendered");
            conn.create_pixmap(screen.root_depth, pix, win, r.w as u16, r.h as u16).unwrap();
            upload(&conn, pix, &r);
            conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().background_pixmap(pix)).unwrap();
            conn.map_window(win).unwrap();
            roundtrip(&conn);
            tl.mark("map");
            tl.mark("drawn");
        }
        Variant::ShmBgPremap => {
            r = done_rx.recv().unwrap();
            tl.mark("rendered");
            conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().background_pixmap(pix)).unwrap();
            conn.map_window(win).unwrap();
            roundtrip(&conn);
            tl.mark("map");
            tl.mark("drawn");
        }
        Variant::ShmBg => {
            set_opacity0(&conn);
            conn.map_window(win).unwrap();
            conn.flush().unwrap();
            tl.mark("map");
            r = done_rx.recv().unwrap();
            tl.mark("rendered");
            conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().background_pixmap(pix)).unwrap();
            conn.clear_area(false, win, 0, 0, 0, 0).unwrap();
            conn.delete_property(win, atoms._NET_WM_WINDOW_OPACITY).unwrap();
            roundtrip(&conn);
            tl.mark("drawn");
        }
        Variant::Expose | Variant::Opacity => {
            if variant == Variant::Opacity {
                set_opacity0(&conn);
            }
            conn.map_window(win).unwrap();
            conn.flush().unwrap();
            tl.mark("map");
            r = done_rx.recv().unwrap();
            tl.mark("rendered");
            conn.create_pixmap(screen.root_depth, pix, win, r.w as u16, r.h as u16).unwrap();
            upload(&conn, pix, &r);
            roundtrip(&conn);
            tl.mark("uploaded");
            while let Some(e) = conn.poll_for_event().unwrap() {
                handle(e, &mut exposed, &mut tl);
            }
            while !exposed {
                let e = conn.wait_for_event().unwrap();
                handle(e, &mut exposed, &mut tl);
            }
            conn.copy_area(pix, win, gc, 0, 0, 0, 0, r.w as u16, r.h as u16).unwrap();
            if variant == Variant::Opacity {
                conn.delete_property(win, atoms._NET_WM_WINDOW_OPACITY).unwrap();
            }
            roundtrip(&conn);
            tl.mark("drawn");
        }
        Variant::Naive => {
            conn.map_window(win).unwrap();
            conn.flush().unwrap();
            tl.mark("map");
            while !exposed {
                let e = conn.wait_for_event().unwrap();
                handle(e, &mut exposed, &mut tl);
            }
            r = done_rx.recv().unwrap();
            tl.mark("rendered");
            upload(&conn, win, &r);
            roundtrip(&conn);
            tl.mark("drawn");
        }
    }
    tl.kv("read_us", r.read_us);
    tl.kv("work_us", r.work_us);
    if let Some(t) = &r.t {
        tl.kv("decode_us", t.decode_us);
        tl.kv("decoded_w", u64::from(t.decoded_w));
        tl.kv("resize_us", t.resize_us);
        tl.kv("icc_us", t.icc_us);
        tl.kv("write_us", t.write_us);
    }
    tl.kv("w", u64::from(r.w));
    tl.kv("h", u64::from(r.h));

    // Hold, repainting on Expose and answering sync requests, then exit without teardown.
    let end = now_ns() + hold_ms * 1_000_000;
    let mut printed = false;
    while now_ns() < end {
        while let Some(e) = conn.poll_for_event().unwrap() {
            let is_expose = matches!(e, Event::Expose(_));
            let is_conf = matches!(e, Event::ConfigureNotify(_));
            handle(e, &mut exposed, &mut tl);
            if is_expose {
                match variant {
                    Variant::Naive => upload(&conn, win, &r),
                    Variant::Expose | Variant::Opacity => {
                        conn.copy_area(pix, win, gc, 0, 0, 0, 0, r.w as u16, r.h as u16).unwrap();
                    }
                    _ => {} // background_pixmap repaints itself
                }
            }
            if is_conf
                && let (Some(c), Some(v)) = (counter, sync_value.take())
            {
                conn.sync_set_counter(c, v).unwrap();
            }
            conn.flush().unwrap();
        }
        if !printed {
            tl.print();
            use std::io::Write as _;
            std::io::stdout().flush().unwrap();
            printed = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    std::process::exit(0);
}
