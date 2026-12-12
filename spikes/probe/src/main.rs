// Spike S3: the flicker probe and first-frame timer, run on the real desktop.
//
// spike-probe [--runs N] [--expect RAW W H] [--dump DIR] --config 'NAME|CMD ARG...' [--config ...]
//
// Puts a magenta backdrop window (below normal windows) over the screen, then for each run spawns
// CMD with `--t0 NS` appended, watches the root for the new top-level, and grabs horizontal
// strips of the client area from the root window (which, under xfwm4's compositor, holds what is
// on screen) as fast as it can. Each grab is classified against the final grab:
//   backdrop: >= 98% magenta (window not yet visible)
//   final:    <= 0.5% of pixels differ from the final grab by more than 8 per channel
//   other:    anything else = something visible that was not the final image (flicker).
// Runs of the configs are interleaved.

use std::process::{Command, Stdio};
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie { _NET_WM_STATE, _NET_WM_STATE_BELOW, _NET_ACTIVE_WINDOW, _MOTIF_WM_HINTS, _NET_WM_NAME, UTF8_STRING, }
}

static NO_GRAB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const STRIPS: usize = 9;
const STRIP_ROWS: u16 = 2;
const MAGENTA: [u8; 3] = [0xFF, 0x00, 0xFF]; // B, G, R

fn now_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

struct Grab {
    t_us: u64,
    deco_mag: f64, // magenta fraction of a strip through the title bar
    px: Vec<u8>, // STRIPS * STRIP_ROWS rows of w BGRX pixels
    geom: (i16, i16, u16, u16),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Backdrop,
    Final,
    Other,
}

struct RunResult {
    t_map_us: u64,
    t_visible_us: Option<u64>,
    t_final_us: Option<u64>,
    t_deco_us: Option<u64>,
    grabs: usize,
    other: usize,
    other_desc: Vec<String>,
    geom_changes: usize,
    grab_period_us: u64,
    expect_match: Option<f64>,
    app: String,
}

fn main() {
    let mut runs = 10usize;
    let mut configs: Vec<(String, Vec<String>)> = vec![];
    let mut expect: Option<(Vec<u8>, u32, u32)> = None;
    let mut dump: Option<String> = None;
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--runs" => runs = a.next().unwrap().parse().unwrap(),
            "--config" => {
                let s = a.next().unwrap();
                let (name, cmd) = s.split_once('|').unwrap();
                configs.push((name.to_string(), cmd.split_whitespace().map(String::from).collect()));
            }
            "--expect" => {
                let p = a.next().unwrap();
                let w = a.next().unwrap().parse().unwrap();
                let h = a.next().unwrap().parse().unwrap();
                expect = Some((std::fs::read(p).unwrap(), w, h));
            }
            "--dump" => dump = Some(a.next().unwrap()),
            "--no-grab" => NO_GRAB.store(true, std::sync::atomic::Ordering::Relaxed),
            o => panic!("arg {o}"),
        }
    }

    let (conn, sn) = x11rb::connect(None).unwrap();
    let screen = conn.setup().roots[sn].clone();
    let root = screen.root;
    let atoms = Atoms::new(&conn).unwrap().reply().unwrap();

    // Backdrop: undecorated, below other windows, solid magenta.
    let bd = conn.generate_id().unwrap();
    let magenta_pixel = 0x00FF_00FFu32;
    conn.create_window(
        screen.root_depth,
        bd,
        root,
        0,
        0,
        screen.width_in_pixels,
        screen.height_in_pixels,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().background_pixel(magenta_pixel),
    )
    .unwrap();
    conn.change_property32(PropMode::REPLACE, bd, atoms._MOTIF_WM_HINTS, atoms._MOTIF_WM_HINTS, &[2, 0, 0, 0, 0])
        .unwrap();
    conn.change_property8(PropMode::REPLACE, bd, atoms._NET_WM_NAME, atoms.UTF8_STRING, b"probe-backdrop").unwrap();
    conn.map_window(bd).unwrap();
    conn.flush().unwrap();
    std::thread::sleep(Duration::from_millis(600));
    conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY))
        .unwrap();
    conn.flush().unwrap();
    while conn.poll_for_event().unwrap().is_some() {}

    let mut all: Vec<Vec<RunResult>> = configs.iter().map(|_| vec![]).collect();
    for i in 0..runs {
        for (ci, (name, cmd)) in configs.iter().enumerate() {
            // Raise and activate the backdrop so it covers every other window.
            let ev = ClientMessageEvent::new(32, bd, atoms._NET_ACTIVE_WINDOW, [2u32, 0, 0, 0, 0]);
            conn.send_event(false, root, EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT, ev).unwrap();
            conn.configure_window(bd, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE)).unwrap();
            conn.flush().unwrap();
            std::thread::sleep(Duration::from_millis(300));
            while conn.poll_for_event().unwrap().is_some() {}
            let r = run_once(&conn, root, cmd, expect.as_ref(), dump.as_deref().map(|d| format!("{d}/{name}-{i}")));
            println!(
                "run cfg={name} i={i} t_map={} t_deco={} t_visible={} t_final={} grabs={} other={} geom_changes={} grab_period_us={} expect_match={} {} | {}",
                r.t_map_us,
                r.t_deco_us.map_or("-".into(), |v| v.to_string()),
                r.t_visible_us.map_or("-".into(), |v| v.to_string()),
                r.t_final_us.map_or("-".into(), |v| v.to_string()),
                r.grabs,
                r.other,
                r.geom_changes,
                r.grab_period_us,
                r.expect_match.map_or("-".into(), |v| format!("{v:.4}")),
                r.other_desc.join(","),
                r.app.trim()
            );
            all[ci].push(r);
        }
    }
    println!();
    for (ci, (name, _)) in configs.iter().enumerate() {
        let rs = &all[ci];
        let med = |mut v: Vec<u64>| -> String {
            if v.is_empty() {
                return "-".into();
            }
            v.sort_unstable();
            format!("{:.1}", v[v.len() / 2] as f64 / 1000.0)
        };
        let p = |mut v: Vec<u64>, q: f64| -> String {
            if v.is_empty() {
                return "-".into();
            }
            v.sort_unstable();
            format!("{:.1}", v[((v.len() - 1) as f64 * q).round() as usize] as f64 / 1000.0)
        };
        let fin: Vec<u64> = rs.iter().filter_map(|r| r.t_final_us).collect();
        println!(
"summary cfg={name} n={} final_ms(min/med/p90/max)={}/{}/{}/{} deco_lead_ms_max={} visible_ms_med={} map_ms_med={} runs_with_flicker={} total_other_grabs={} geom_changes={}",
            rs.len(),
            p(fin.clone(), 0.0),
            med(fin.clone()),
            p(fin.clone(), 0.9),
            p(fin, 1.0),
            rs.iter().filter_map(|r| Some(r.t_final_us? as i64 - r.t_deco_us? as i64)).max().map_or("-".into(), |v| format!("{:.1}", v as f64 / 1000.0)),
            med(rs.iter().filter_map(|r| r.t_visible_us).collect()),
            med(rs.iter().map(|r| r.t_map_us).collect()),
            rs.iter().filter(|r| r.other > 0).count(),
            rs.iter().map(|r| r.other).sum::<usize>(),
            rs.iter().map(|r| r.geom_changes).sum::<usize>(),
        );
    }
    conn.destroy_window(bd).unwrap();
    conn.flush().unwrap();
}

fn run_once(
    conn: &x11rb::rust_connection::RustConnection,
    root: Window,
    cmd: &[String],
    expect: Option<&(Vec<u8>, u32, u32)>,
    dump: Option<String>,
) -> RunResult {
    let t0 = now_ns();
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .arg("--t0")
        .arg(t0.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let us = || (now_ns() - t0) / 1000;

    // Wait for a new top-level to map.
    let frame;
    let t_map_us;
    loop {
        if let Some(e) = conn.poll_for_event().unwrap() {
            if let Event::MapNotify(m) = e
                && m.event == root
                && !m.override_redirect
            {
                frame = m.window;
                t_map_us = us();
                break;
            }
        } else {
            std::thread::sleep(Duration::from_micros(100));
        }
        assert!(us() < 5_000_000, "no window mapped in 5 s");
    }

    let client_rect = |conn: &x11rb::rust_connection::RustConnection| -> Option<(i16, i16, u16, u16)> {
        let tree = conn.query_tree(frame).ok()?.reply().ok()?;
        let mut best: Option<(u32, Window, u16, u16)> = None;
        for c in tree.children {
            let g = conn.get_geometry(c).ok()?.reply().ok()?;
            let area = u32::from(g.width) * u32::from(g.height);
            if best.is_none_or(|b| area > b.0) {
                best = Some((area, c, g.width, g.height));
            }
        }
        let (_, c, w, h) = best?;
        let t = conn.translate_coordinates(c, root, 0, 0).ok()?.reply().ok()?;
        Some((t.dst_x, t.dst_y, w, h))
    };

    let mut grabs: Vec<Grab> = vec![];
    let mut geom = client_rect(conn).unwrap_or((0, 0, 1, 1));
    let fgeom = conn.get_geometry(frame).unwrap().reply().unwrap();
    let mut geom_changes = 0;
    let mut gone = false;
    let mut n = 0u32;
    while !gone && us() < 8_000_000 {
        while let Some(e) = conn.poll_for_event().unwrap() {
            match e {
                Event::UnmapNotify(u) if u.window == frame => gone = true,
                Event::DestroyNotify(d) if d.window == frame => gone = true,
                _ => {}
            }
        }
        if gone {
            break;
        }
        if NO_GRAB.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        n += 1;
        if n % 8 == 0
            && let Some(g) = client_rect(conn)
            && g != geom
        {
            geom = g;
            geom_changes += 1;
        }
        let (x, y, w, h) = geom;
        conn.grab_server().unwrap();
        let cookies: Vec<_> = (0..STRIPS)
            .map(|s| {
                let sy = y + ((u32::from(h) - u32::from(STRIP_ROWS)) * s as u32 / (STRIPS as u32 - 1)) as i16;
                conn.get_image(ImageFormat::Z_PIXMAP, root, x, sy, w, STRIP_ROWS, !0).unwrap()
            })
            .collect();
        // Title strip: between the frame's top edge and the client's top, if there is a gap.
        let deco_y = if geom.1 > fgeom.y + 4 { fgeom.y + (geom.1 - fgeom.y) / 2 } else { fgeom.y };
        let deco_c = conn.get_image(ImageFormat::Z_PIXMAP, root, fgeom.x, deco_y, fgeom.width.max(1), 1, !0).unwrap();
        conn.ungrab_server().unwrap();
        let t_us = us();
        let mut px = Vec::with_capacity(usize::from(w) * 4 * STRIPS * usize::from(STRIP_ROWS));
        let mut ok = true;
        for c in cookies {
            match c.reply() {
                Ok(r) => px.extend_from_slice(&r.data),
                Err(_) => ok = false,
            }
        }
        let deco_mag = deco_c.reply().map(|r| magenta_frac(&r.data)).unwrap_or(1.0);
        if ok {
            grabs.push(Grab { t_us, deco_mag, px, geom });
        }
    }
    let mut app = String::new();
    use std::io::Read as _;
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut app);
    }
    let _ = child.wait();

    // Final = last grab that is not backdrop.
    let classify_bd = |g: &Grab| magenta_frac(&g.px) >= 0.98;
    // Reference frame: the last visible grab at least 30 ms before the window went away, so the
    // closing transition is never taken as the final image.
    let last_vis = grabs.iter().rposition(|g| !classify_bd(g));
    let final_idx = last_vis.and_then(|lv| {
        let cutoff = grabs[lv].t_us.saturating_sub(30_000);
        grabs[..=lv].iter().rposition(|g| g.t_us <= cutoff && !classify_bd(g))
    });
    let mut res = RunResult {
        t_map_us,
        t_visible_us: None,
        t_final_us: None,
        t_deco_us: grabs.iter().find(|g| g.deco_mag < 0.5).map(|g| g.t_us),
        grabs: grabs.len(),
        other: 0,
        other_desc: vec![],
        geom_changes,
        grab_period_us: 0,
        expect_match: None,
        app,
    };
    if grabs.len() > 1 {
        res.grab_period_us = (grabs.last().unwrap().t_us - grabs[0].t_us) / (grabs.len() as u64 - 1);
    }
    let Some(fi) = final_idx else { return res };
    let fin = &grabs[fi];
    let mut classes = vec![];
    for g in &grabs[..=fi] {
        let c = if classify_bd(g) {
            Class::Backdrop
        } else if g.geom == fin.geom && diff_frac(&g.px, &fin.px) <= 0.005 {
            Class::Final
        } else {
            Class::Other
        };
        classes.push(c);
    }
    // Backdrop grabs after the window first became visible count as flicker too.
    let first_vis = classes.iter().position(|c| *c != Class::Backdrop);
    if let Some(fv) = first_vis {
        res.t_visible_us = Some(grabs[fv].t_us);
        for (k, c) in classes.iter().enumerate().skip(fv) {
            if *c != Class::Final {
                res.other += 1;
                if res.other_desc.len() < 4 {
                    let g = &grabs[k];
                    let (b, gg, r) = mean(&g.px);
                    res.other_desc.push(format!(
                        "[t={}ms {:?} mag={:.2} diff={:.2} mean=#{r:02x}{gg:02x}{b:02x}]",
                        g.t_us / 1000,
                        c,
                        magenta_frac(&g.px),
                        if g.geom == fin.geom { diff_frac(&g.px, &fin.px) } else { 1.0 },
                    ));
                    if let Some(d) = &dump {
                        write_ppm(&format!("{d}-other{k}.ppm"), &g.px, g.geom.2);
                    }
                }
            }
        }
    }
    res.t_final_us = classes.iter().position(|c| *c == Class::Final).map(|k| grabs[k].t_us);
    if let Some(d) = &dump {
        write_ppm(&format!("{d}-final.ppm"), &fin.px, fin.geom.2);
    }
    if let Some((ex, ew, eh)) = expect
        && u32::from(fin.geom.2) == *ew
        && u32::from(fin.geom.3) == *eh
    {
        // Compare the final strips with the same rows of the expected image.
        let (w, h) = (*ew as usize, *eh as usize);
        let mut want = vec![];
        for s in 0..STRIPS {
            let sy = (h - STRIP_ROWS as usize) * s / (STRIPS - 1);
            want.extend_from_slice(&ex[sy * w * 4..(sy + STRIP_ROWS as usize) * w * 4]);
        }
        res.expect_match = Some(1.0 - diff_frac(&fin.px, &want));
    }
    res
}

fn magenta_frac(px: &[u8]) -> f64 {
    let n = px.len() / 4;
    let m = px.chunks_exact(4).filter(|p| near(p[0], MAGENTA[0]) && near(p[1], MAGENTA[1]) && near(p[2], MAGENTA[2])).count();
    m as f64 / n.max(1) as f64
}
fn near(a: u8, b: u8) -> bool {
    a.abs_diff(b) <= 8
}
fn diff_frac(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() {
        return 1.0;
    }
    let n = a.len() / 4;
    let d = a
        .chunks_exact(4)
        .zip(b.chunks_exact(4))
        .filter(|(p, q)| !(near(p[0], q[0]) && near(p[1], q[1]) && near(p[2], q[2])))
        .count();
    d as f64 / n.max(1) as f64
}
fn mean(px: &[u8]) -> (u8, u8, u8) {
    let n = (px.len() / 4).max(1) as u64;
    let mut s = [0u64; 3];
    for p in px.chunks_exact(4) {
        s[0] += u64::from(p[0]);
        s[1] += u64::from(p[1]);
        s[2] += u64::from(p[2]);
    }
    ((s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8)
}
fn write_ppm(path: &str, px: &[u8], w: u16) {
    let w = usize::from(w);
    let h = px.len() / 4 / w.max(1);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in px.chunks_exact(4) {
        out.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    let _ = std::fs::write(path, out);
}
