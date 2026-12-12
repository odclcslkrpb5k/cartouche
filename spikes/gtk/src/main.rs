// Spike S2: the same image in GTK 4 (GtkPicture + GdkMemoryTexture), plain gtk::init.
// spike-gtk --raw PATH W H [--hold-ms N] --t0 NS
use gtk4 as gtk;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::Cell;
use std::rc::Rc;

fn now_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn main() {
    let t_main = now_ns();
    let mut a = std::env::args().skip(1);
    let (mut path, mut w, mut h, mut t0, mut hold) = (String::new(), 0i32, 0i32, t_main, 400u64);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--raw" => {
                path = a.next().unwrap();
                w = a.next().unwrap().parse().unwrap();
                h = a.next().unwrap().parse().unwrap();
            }
            "--t0" => t0 = a.next().unwrap().parse().unwrap(),
            "--hold-ms" => hold = a.next().unwrap().parse().unwrap(),
            o => panic!("arg {o}"),
        }
    }
    let us = move || (now_ns() - t0) / 1000;
    let mut tl = format!("main={}", (t_main - t0) / 1000);
    let px = std::fs::read(&path).unwrap();
    gtk::init().unwrap();
    tl += &format!(" init={}", us());
    let bytes = glib::Bytes::from_owned(px);
    let tex = gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8, &bytes, (w * 4) as usize);
    let pic = gtk::Picture::for_paintable(&tex);
    pic.set_content_fit(gtk::ContentFit::Fill);
    let win = gtk::Window::new();
    win.set_title(Some("cartouche-spike-gtk"));
    win.set_default_size(w, h);
    win.set_child(Some(&pic));
    let done = Rc::new(Cell::new(false));
    let tl2 = tl.clone();
    win.connect_map(move |win| {
        let fc = win.frame_clock().unwrap();
        let done = done.clone();
        let tl = format!("{tl2} mapped={}", us());
        fc.connect_after_paint(move |_| {
            if done.replace(true) {
                return;
            }
            println!("timeline {tl} drawn={}", us());
            use std::io::Write as _;
            std::io::stdout().flush().unwrap();
            glib::timeout_add_local_once(std::time::Duration::from_millis(hold), || std::process::exit(0));
        });
    });
    win.present();
    glib::MainLoop::new(None, false).run();
}
