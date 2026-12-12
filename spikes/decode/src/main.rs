// Spike S4: decode + scale timings. spike-decode [--runs N] FILE...
// For each file: probe, then every backend/filter combination rendering to fit 1916x1008
// (this host's work area minus xfwm4's frame). Median of N runs, warm cache, one thread.
#[path = "../../x11/src/pipeline.rs"]
mod pipeline;
use pipeline::{Backend, Filter};
use std::time::Instant;

fn main() {
    let mut runs = 7usize;
    let mut files = vec![];
    let mut v1 = false;
    let mut only: Option<String> = None;
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--runs" => runs = a.next().unwrap().parse().unwrap(),
            "--v1" => v1 = true,
            "--only" => only = Some(a.next().unwrap()),
            _ => files.push(x),
        }
    }
    if !v1 {
        return v2(&files, runs, only.as_deref());
    }
    let combos: &[(&str, Backend, Filter)] = &[
        ("zune+lanczos3", Backend::Zune, Filter::Lanczos3),
        ("zune+bilinear", Backend::Zune, Filter::Bilinear),
        ("zune+box", Backend::Zune, Filter::Box),
        ("jdec-full+lanczos3", Backend::JdecFull, Filter::Lanczos3),
        ("jdec-scaled+lanczos3", Backend::JdecScaled, Filter::Lanczos3),
        ("jdec-scaled+box", Backend::JdecScaled, Filter::Box),
    ];
    for f in &files {
        let data = std::fs::read(f).unwrap();
        let kind = pipeline::sniff(&data).unwrap();
        let t = Instant::now();
        let (w, h, o) = pipeline::probe(kind, &data).unwrap();
        let probe_us = t.elapsed().as_micros();
        let (ow, oh) = pipeline::oriented(w, h, o);
        let (tw, th) = pipeline::fit(ow, oh, 1916, 1008);
        println!("{f}: {w}x{h} orient={o} -> {tw}x{th}, probe {probe_us} us");
        let list: Vec<_> = if matches!(kind, pipeline::Kind::Png) {
            vec![("png+lanczos3", Backend::Zune, Filter::Lanczos3), ("png+box", Backend::Zune, Filter::Box)]
        } else {
            combos.to_vec()
        };
        for (name, b, fl) in list {
            let mut tot = vec![]; let mut dec = vec![]; let mut rs = vec![]; let mut or = vec![]; let mut dw = 0;
            for _ in 0..runs {
                let t = Instant::now();
                let (_px, tm) = pipeline::render(kind, &data, o, tw, th, b, fl).unwrap();
                tot.push(t.elapsed().as_micros() as u64);
                dec.push(tm.decode_us); rs.push(tm.resize_us); or.push(tm.orient_us); dw = tm.decoded_w;
            }
            let med = |mut v: Vec<u64>| { v.sort_unstable(); v[v.len() / 2] as f64 / 1000.0 };
            println!("  {name:22} total {:6.1} ms  decode {:6.1}  resize {:5.1}  orient {:4.1}  (decoded width {dw})",
                med(tot), med(dec), med(rs), med(or));
        }
    }
}

fn v2(files: &[String], runs: usize, only: Option<&str>) {
    use pipeline::JpegChoice;
    let combos: &[(&str, JpegChoice, Filter)] = &[
        ("auto+lanczos3", JpegChoice::Auto, Filter::Lanczos3),
        ("auto+box", JpegChoice::Auto, Filter::Box),
        ("zune+lanczos3", JpegChoice::Zune, Filter::Lanczos3),
        ("jdec+lanczos3", JpegChoice::Jdec, Filter::Lanczos3),
    ];
    for f in files {
        let data = std::fs::read(f).unwrap();
        let kind = pipeline::sniff(&data).unwrap();
        let (w, h, o) = pipeline::probe(kind, &data).unwrap();
        let (ow, oh) = pipeline::oriented(w, h, o);
        let (tw, th) = pipeline::fit(ow, oh, 1916, 1008);
        println!("{f}: {w}x{h} orient={o} -> {tw}x{th}");
        let mut dst = vec![0u8; tw as usize * th as usize * 4];
        for (name, c, fl) in combos {
            if only.is_some_and(|o| o != *name) || (matches!(kind, pipeline::Kind::Png) && *c != JpegChoice::Auto) {
                continue;
            }
            let mut v: Vec<(u64, pipeline::TimingsV2)> = vec![];
            for _ in 0..runs {
                let t = Instant::now();
                let tm = pipeline::render_into(kind, &data, o, tw, th, *c, *fl, &mut dst).unwrap();
                v.push((t.elapsed().as_micros() as u64, tm));
            }
            v.sort_by_key(|x| x.0);
            let (tot, tm) = v[v.len() / 2];
            let p90 = v[((v.len() - 1) as f64 * 0.9).round() as usize].0;
            println!("  {name:15} total {:6.1} (p90 {:6.1}) decode {:6.1} resize {:5.1} icc {:4.1} write {:4.1}  [w={} prog={} icc={}]",
                tot as f64 / 1e3, p90 as f64 / 1e3, tm.decode_us as f64 / 1e3, tm.resize_us as f64 / 1e3,
                tm.icc_us as f64 / 1e3, tm.write_us as f64 / 1e3, tm.decoded_w, tm.progressive, tm.had_icc);
        }
    }
}
