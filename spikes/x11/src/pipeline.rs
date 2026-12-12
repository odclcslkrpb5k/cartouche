// Spike decode + scale pipeline, shared by spike-x11 and spike-decode (via #[path]).
// Output is always BGRX (X11 depth-24 little-endian ZPixmap byte order).

use fast_image_resize::{self as fir, images::Image, PixelType, ResizeAlg, ResizeOptions, Resizer};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// zune-jpeg full decode (BGRA out) + resample.
    Zune,
    /// jpeg-decoder with DCT scaling to >= target, then resample.
    JdecScaled,
    /// jpeg-decoder full decode, then resample.
    JdecFull,
}

impl Backend {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "zune" => Some(Self::Zune),
            "jdec-scaled" => Some(Self::JdecScaled),
            "jdec-full" => Some(Self::JdecFull),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Lanczos3,
    Box,
    Bilinear,
}

impl Filter {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "lanczos3" => Some(Self::Lanczos3),
            "box" => Some(Self::Box),
            "bilinear" => Some(Self::Bilinear),
            _ => None,
        }
    }
    fn alg(self) -> ResizeAlg {
        use fir::FilterType as F;
        match self {
            Self::Lanczos3 => ResizeAlg::Convolution(F::Lanczos3),
            Self::Box => ResizeAlg::Convolution(F::Box),
            Self::Bilinear => ResizeAlg::Convolution(F::Bilinear),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Jpeg,
    Png,
}

pub fn sniff(head: &[u8]) -> Option<Kind> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Kind::Jpeg)
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else {
        None
    }
}

/// Header-only probe: (width, height, exif orientation 1..=8).
pub fn probe(kind: Kind, data: &[u8]) -> Result<(u32, u32, u8), String> {
    match kind {
        Kind::Jpeg => {
            let mut d = zune_jpeg::JpegDecoder::new(zune_core::bytestream::ZCursor::new(data));
            d.decode_headers().map_err(|e| format!("{e:?}"))?;
            let (w, h) = d.dimensions().ok_or("no dims")?;
            let orient = exif_orientation(data).unwrap_or(1);
            Ok((w as u32, h as u32, orient))
        }
        Kind::Png => {
            let dec = png::Decoder::new(std::io::Cursor::new(data));
            let r = dec.read_info().map_err(|e| e.to_string())?;
            let i = r.info();
            Ok((i.width, i.height, 1))
        }
    }
}

/// Minimal EXIF orientation reader (APP1 "Exif\0\0", TIFF IFD0 tag 0x0112). Spike quality.
fn exif_orientation(d: &[u8]) -> Option<u8> {
    let mut i = 2usize;
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            return None;
        }
        let marker = d[i + 1];
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if marker == 0xE1 && d.get(i + 4..i + 10) == Some(b"Exif\0\0") {
            let t = d.get(i + 10..i + 2 + len)?;
            let le = t.get(0..2)? == b"II";
            let u16_at = |o: usize| -> Option<u16> {
                let b = t.get(o..o + 2)?;
                Some(if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
            };
            let u32_at = |o: usize| -> Option<u32> {
                let b = t.get(o..o + 4)?;
                let a = [b[0], b[1], b[2], b[3]];
                Some(if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
            };
            let ifd = u32_at(4)? as usize;
            let n = u16_at(ifd)? as usize;
            for k in 0..n {
                let e = ifd + 2 + k * 12;
                if u16_at(e)? == 0x0112 {
                    return u8::try_from(u16_at(e + 8)?).ok();
                }
            }
            return None;
        }
        if marker == 0xDA {
            return None;
        }
        i += 2 + len;
    }
    None
}

/// Size of the image after orientation is applied.
pub fn oriented(w: u32, h: u32, o: u8) -> (u32, u32) {
    if (5..=8).contains(&o) { (h, w) } else { (w, h) }
}

/// Fit (w,h) into (bw,bh) keeping aspect, never upscaling.
pub fn fit(w: u32, h: u32, bw: u32, bh: u32) -> (u32, u32) {
    if w <= bw && h <= bh {
        return (w, h);
    }
    let s = f64::min(bw as f64 / w as f64, bh as f64 / h as f64);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

pub struct Timings {
    pub decode_us: u64,
    pub decoded_w: u32,
    pub decoded_h: u32,
    pub resize_us: u64,
    pub orient_us: u64,
}

/// Decode and scale to exactly (tw, th) in *displayed* (oriented) space. BGRX out.
pub fn render(
    kind: Kind,
    data: &[u8],
    orient: u8,
    tw: u32,
    th: u32,
    backend: Backend,
    filter: Filter,
) -> Result<(Vec<u8>, Timings), String> {
    // Target in stored (pre-orientation) space.
    let (sw, sh) = if (5..=8).contains(&orient) { (th, tw) } else { (tw, th) };
    let t = Instant::now();
    let (src, w, h) = decode_bgra(kind, data, sw, sh, backend)?;
    let decode_us = t.elapsed().as_micros() as u64;

    let t = Instant::now();
    let scaled = if (w, h) == (sw, sh) {
        src
    } else {
        let src_img = Image::from_vec_u8(w, h, src, PixelType::U8x4).map_err(|e| e.to_string())?;
        let mut dst = Image::new(sw, sh, PixelType::U8x4);
        let mut r = Resizer::new();
        r.resize(&src_img, &mut dst, &ResizeOptions::new().resize_alg(filter.alg()))
            .map_err(|e| e.to_string())?;
        dst.into_vec()
    };
    let resize_us = t.elapsed().as_micros() as u64;

    let t = Instant::now();
    let out = apply_orientation(&scaled, sw, sh, orient);
    let orient_us = t.elapsed().as_micros() as u64;
    Ok((out, Timings { decode_us, decoded_w: w, decoded_h: h, resize_us, orient_us }))
}

fn decode_bgra(kind: Kind, data: &[u8], sw: u32, sh: u32, backend: Backend) -> Result<(Vec<u8>, u32, u32), String> {
    match (kind, backend) {
        (Kind::Jpeg, Backend::Zune) => {
            let opts = zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::BGRA);
            let mut d = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(data), opts);
            let px = d.decode().map_err(|e| format!("{e:?}"))?;
            let (w, h) = d.dimensions().ok_or("no dims")?;
            Ok((px, w as u32, h as u32))
        }
        (Kind::Jpeg, Backend::JdecScaled | Backend::JdecFull) => {
            let mut d = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
            d.read_info().map_err(|e| e.to_string())?;
            if backend == Backend::JdecScaled {
                d.scale(sw.min(65535) as u16, sh.min(65535) as u16).map_err(|e| e.to_string())?;
            }
            let px = d.decode().map_err(|e| e.to_string())?;
            let info = d.info().ok_or("no info")?;
            let (w, h) = (info.width as u32, info.height as u32);
            let bgra = match info.pixel_format {
                jpeg_decoder::PixelFormat::RGB24 => rgb_to_bgra(&px),
                jpeg_decoder::PixelFormat::L8 => px.iter().flat_map(|&l| [l, l, l, 255]).collect(),
                f => return Err(format!("unsupported {f:?}")),
            };
            Ok((bgra, w, h))
        }
        (Kind::Png, _) => {
            let mut dec = png::Decoder::new(std::io::Cursor::new(data));
            dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut r = dec.read_info().map_err(|e| e.to_string())?;
            let mut buf = vec![0; r.output_buffer_size().ok_or("size")?];
            let fi = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
            buf.truncate(fi.buffer_size());
            let bgra = match fi.color_type {
                png::ColorType::Rgb => rgb_to_bgra(&buf),
                png::ColorType::Rgba => buf.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect(),
                png::ColorType::Grayscale => buf.iter().flat_map(|&l| [l, l, l, 255]).collect(),
                c => return Err(format!("unsupported {c:?}")),
            };
            Ok((bgra, fi.width, fi.height))
        }
    }
}

fn rgb_to_bgra(px: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(px.len() / 3 * 4);
    for p in px.chunks_exact(3) {
        out.extend_from_slice(&[p[2], p[1], p[0], 255]);
    }
    out
}

/// Rotate/flip a 4-byte-per-pixel buffer per EXIF orientation.
fn apply_orientation(src: &[u8], w: u32, h: u32, o: u8) -> Vec<u8> {
    if o <= 1 || o > 8 {
        return src.to_vec();
    }
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = if o >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; src.len()];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match o {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => (x, y),
            };
            let s = (y * w + x) * 4;
            let d = (dy * ow + dx) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    let _ = oh;
    out
}

// ---------------------------------------------------------------------------------------------
// Pipeline v2 (plan draft 3, §4.3): scaled decode -> 3-channel resize -> ICC at target size ->
// orientation folded into one BGRX write into the destination (an SHM segment in the viewer).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JpegChoice {
    /// jpeg-decoder scaled for baseline, zune-jpeg for progressive.
    Auto,
    Zune,
    Jdec,
}

impl JpegChoice {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "zune" => Some(Self::Zune),
            "jdec" => Some(Self::Jdec),
            _ => None,
        }
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct TimingsV2 {
    pub decode_us: u64,
    pub decoded_w: u32,
    pub resize_us: u64,
    pub icc_us: u64,
    pub write_us: u64,
    pub progressive: bool,
    pub had_icc: bool,
}

pub fn is_progressive(d: &[u8]) -> bool {
    let mut i = 2usize;
    while i + 4 <= d.len() && d[i] == 0xFF {
        let m = d[i + 1];
        if m == 0xC2 || m == 0xC6 || m == 0xCA || m == 0xCE {
            return true;
        }
        if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC {
            return false;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        i += 2 + len;
    }
    false
}

/// Render into `dst` (BGRX, stride tw*4), (tw, th) in displayed (oriented) space.
pub fn render_into(
    kind: Kind,
    data: &[u8],
    orient: u8,
    tw: u32,
    th: u32,
    choice: JpegChoice,
    filter: Filter,
    dst: &mut [u8],
) -> Result<TimingsV2, String> {
    let mut tm = TimingsV2::default();
    let (sw, sh) = if (5..=8).contains(&orient) { (th, tw) } else { (tw, th) };

    // 1. Decode to RGB (3 channels), scaled where the decoder can.
    let t = Instant::now();
    let (rgb, w, h, icc) = match kind {
        Kind::Jpeg => {
            tm.progressive = is_progressive(data);
            let use_zune = match choice {
                JpegChoice::Zune => true,
                JpegChoice::Jdec => false,
                JpegChoice::Auto => tm.progressive,
            };
            if use_zune {
                let opts = zune_core::options::DecoderOptions::default()
                    .jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::RGB);
                let mut d = zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(data), opts);
                let px = d.decode().map_err(|e| format!("{e:?}"))?;
                let (w, h) = d.dimensions().ok_or("dims")?;
                let icc = d.icc_profile();
                (px, w as u32, h as u32, icc)
            } else {
                let mut d = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
                d.read_info().map_err(|e| e.to_string())?;
                let icc = d.icc_profile();
                d.scale(sw.min(65535) as u16, sh.min(65535) as u16).map_err(|e| e.to_string())?;
                let px = d.decode().map_err(|e| e.to_string())?;
                let info = d.info().ok_or("info")?;
                let px = match info.pixel_format {
                    jpeg_decoder::PixelFormat::RGB24 => px,
                    jpeg_decoder::PixelFormat::L8 => px.iter().flat_map(|&l| [l, l, l]).collect(),
                    f => return Err(format!("unsupported {f:?}")),
                };
                (px, u32::from(info.width), u32::from(info.height), icc)
            }
        }
        Kind::Png => {
            let mut dec = png::Decoder::new(std::io::Cursor::new(data));
            dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut r = dec.read_info().map_err(|e| e.to_string())?;
            let icc = r.info().icc_profile.as_ref().map(|c| c.to_vec());
            let mut buf = vec![0; r.output_buffer_size().ok_or("size")?];
            let fi = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
            buf.truncate(fi.buffer_size());
            let px = match fi.color_type {
                png::ColorType::Rgb => buf,
                png::ColorType::Rgba => buf.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect(),
                png::ColorType::Grayscale => buf.iter().flat_map(|&l| [l, l, l]).collect(),
                c => return Err(format!("unsupported {c:?}")),
            };
            (px, fi.width, fi.height, icc)
        }
    };
    tm.decode_us = t.elapsed().as_micros() as u64;
    tm.decoded_w = w;

    // 2. Resize in 3 channels, stored axes.
    let t = Instant::now();
    let mut small = if (w, h) == (sw, sh) {
        rgb
    } else {
        let src = Image::from_vec_u8(w, h, rgb, PixelType::U8x3).map_err(|e| e.to_string())?;
        let mut d = Image::new(sw, sh, PixelType::U8x3);
        Resizer::new()
            .resize(&src, &mut d, &ResizeOptions::new().resize_alg(filter.alg()))
            .map_err(|e| e.to_string())?;
        d.into_vec()
    };
    tm.resize_us = t.elapsed().as_micros() as u64;

    // 3. ICC -> sRGB at target size (skipped when absent).
    use moxcms::TransformExecutor as _;
    let t = Instant::now();
    if let Some(icc) = icc
        && let Ok(src_p) = moxcms::ColorProfile::new_from_slice(&icc)
    {
        tm.had_icc = true;
        let srgb = moxcms::ColorProfile::new_srgb();
        let x = src_p
            .create_transform_8bit(moxcms::Layout::Rgb, &srgb, moxcms::Layout::Rgb, moxcms::TransformOptions::default())
            .map_err(|e| format!("{e:?}"))?;
        let mut out = vec![0u8; small.len()];
        x.transform(&small, &mut out).map_err(|e| format!("{e:?}"))?;
        small = out;
    }
    tm.icc_us = t.elapsed().as_micros() as u64;

    // 4. Orientation folded into the BGRX write.
    let t = Instant::now();
    write_oriented_bgrx(&small, sw as usize, sh as usize, orient, dst, tw as usize);
    tm.write_us = t.elapsed().as_micros() as u64;
    Ok(tm)
}

fn write_oriented_bgrx(src: &[u8], w: usize, h: usize, o: u8, dst: &mut [u8], dw: usize) {
    if o <= 1 || o > 8 {
        for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
        return;
    }
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match o {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                _ => (y, w - 1 - x),
            };
            let s = (y * w + x) * 3;
            let d = (dy * dw + dx) * 4;
            dst[d] = src[s + 2];
            dst[d + 1] = src[s + 1];
            dst[d + 2] = src[s];
            dst[d + 3] = 255;
        }
    }
}
