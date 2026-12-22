//! PNM (docs/plan.md §5): PBM, PGM and PPM in ASCII (P1–P3) and binary (P4–P6), and PAM (P7),
//! to Netpbm's specifications. Our own decoder, no dependencies.
//!
//! Samples of any maxval up to 65 535 are scaled to 8 bits, rounded to nearest. Reads outside
//! data, so it carries the no-panic lint block (docs/plan.md §7).
#![deny(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::string_slice,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]

use cartouche_format::{
    Channels, Format, FormatError, ImageInfo, Limits, Magic, Meter, Orientation, Raster, Size,
    reserved, units,
};

#[derive(Debug)]
pub struct Pnm;

/// What the samples mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// 1 is black (PBM), or BLACKANDWHITE in PAM where 1 is white.
    Bits {
        one_is_black: bool,
    },
    Grey,
    Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    size: Size,
    kind: Kind,
    alpha: bool,
    maxval: u32,
    ascii: bool,
    /// Where the raster starts.
    data_at: usize,
}

// The answer for any file whose structure is wrong for a PNM, where no more is worth saying.
const BAD: FormatError = FormatError::Corrupt("not a valid PNM header");
// Work per pixel written and per byte of data read, in Meter units (crates/formats/tests/meter.rs).
const PIXEL_WORK: u64 = 4;
const BYTE_WORK: u64 = 2;

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The head of a PNM file: `P1`..`P7`, then whitespace.
fn looks_like_pnm(head: &[u8]) -> bool {
    matches!(head, [b'P', b'1'..=b'7', next, ..] if is_space(*next))
}

/// Whitespace- and comment-separated tokens of a P1–P6 header, from `pos`.
struct Tokens<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Tokens<'_> {
    fn skip_space_and_comments(&mut self) {
        while let Some(&b) = self.data.get(self.pos) {
            if is_space(b) {
                self.pos = self.pos.saturating_add(1);
            } else if b == b'#' {
                while self.data.get(self.pos).is_some_and(|&c| c != b'\n') {
                    self.pos = self.pos.saturating_add(1);
                }
            } else {
                break;
            }
        }
    }

    /// The next unsigned decimal number.
    fn number(&mut self) -> Result<u32, FormatError> {
        self.skip_space_and_comments();
        let start = self.pos;
        let mut value: u32 = 0;
        while let Some(&b) = self.data.get(self.pos).filter(|b| b.is_ascii_digit()) {
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_add(u32::from(b.wrapping_sub(b'0'))))
                .ok_or(BAD)?;
            self.pos = self.pos.saturating_add(1);
        }
        if self.pos == start {
            return Err(if self.pos >= self.data.len() { FormatError::Truncated } else { BAD });
        }
        Ok(value)
    }
}

fn header(data: &[u8]) -> Result<Header, FormatError> {
    if !looks_like_pnm(data) {
        return Err(FormatError::Corrupt("not a PNM file"));
    }
    let digit = data.get(1).copied().unwrap_or(0);
    if digit == b'7' {
        return pam_header(data);
    }
    let mut t = Tokens { data, pos: 2 };
    let (width, height) = (t.number()?, t.number()?);
    let (kind, ascii) = match digit {
        b'1' => (Kind::Bits { one_is_black: true }, true),
        b'2' => (Kind::Grey, true),
        b'3' => (Kind::Rgb, true),
        b'4' => (Kind::Bits { one_is_black: true }, false),
        b'5' => (Kind::Grey, false),
        _ => (Kind::Rgb, false),
    };
    let maxval = if matches!(kind, Kind::Bits { .. }) { 1 } else { t.number()? };
    // Exactly one whitespace byte ends the header of a binary file.
    if !t.data.get(t.pos).copied().is_some_and(is_space) {
        return Err(if t.pos >= data.len() { FormatError::Truncated } else { BAD });
    }
    let data_at = t.pos.saturating_add(1);
    finish(width, height, kind, false, maxval, ascii, data_at)
}

/// PAM: `KEY value` lines up to `ENDHDR`.
fn pam_header(data: &[u8]) -> Result<Header, FormatError> {
    let mut pos = 3; // "P7\n"
    let (mut width, mut height, mut depth, mut maxval) = (None, None, None, None);
    let mut tupltype = String::new();
    loop {
        let rest = data.get(pos..).ok_or(FormatError::Truncated)?;
        let len = rest.iter().position(|&b| b == b'\n').ok_or(FormatError::Truncated)?;
        let line = std::str::from_utf8(rest.get(..len).unwrap_or_default()).map_err(|_e| BAD)?;
        pos = pos.saturating_add(len).saturating_add(1);
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let number = || value.trim().parse::<u32>().map_err(|_e| BAD);
        match key {
            "ENDHDR" => break,
            "WIDTH" => width = Some(number()?),
            "HEIGHT" => height = Some(number()?),
            "DEPTH" => depth = Some(number()?),
            "MAXVAL" => maxval = Some(number()?),
            "TUPLTYPE" => value.trim().clone_into(&mut tupltype),
            _ => return Err(BAD),
        }
    }
    let (width, height, depth, maxval) =
        (width.ok_or(BAD)?, height.ok_or(BAD)?, depth.ok_or(BAD)?, maxval.ok_or(BAD)?);
    let (kind, alpha) = match (tupltype.as_str(), depth) {
        ("BLACKANDWHITE", 1) => (Kind::Bits { one_is_black: false }, false),
        ("BLACKANDWHITE_ALPHA", 2) => (Kind::Bits { one_is_black: false }, true),
        ("GRAYSCALE", 1) => (Kind::Grey, false),
        ("GRAYSCALE_ALPHA", 2) => (Kind::Grey, true),
        ("RGB", 3) => (Kind::Rgb, false),
        ("RGB_ALPHA", 4) => (Kind::Rgb, true),
        _ => return Err(FormatError::Unsupported("a PAM tuple type other than the standard six")),
    };
    // PAM's black-and-white samples are whole bytes (maxval 1), not packed bits.
    finish(
        width,
        height,
        if matches!(kind, Kind::Bits { .. }) { Kind::Grey } else { kind },
        alpha,
        maxval,
        false,
        pos,
    )
}

fn finish(
    width: u32,
    height: u32,
    kind: Kind,
    alpha: bool,
    maxval: u32,
    ascii: bool,
    data_at: usize,
) -> Result<Header, FormatError> {
    if maxval == 0 || maxval > 65_535 {
        return Err(FormatError::Corrupt("a PNM maxval outside 1..65535"));
    }
    let size = Size::new(width, height).ok_or(FormatError::Corrupt("zero-sized PNM"))?;
    Ok(Header { size, kind, alpha, maxval, ascii, data_at })
}

/// Bytes per binary sample: one up to a maxval of 255, two (big-endian) above (Netpbm).
fn wide(maxval: u32) -> usize {
    if maxval < 256 { 1 } else { 2 }
}

/// `v` of `maxval` as 8 bits, rounded to nearest.
fn scale(v: u32, maxval: u32) -> u8 {
    let scaled = v
        .min(maxval)
        .saturating_mul(255)
        .saturating_add(maxval / 2)
        .checked_div(maxval)
        .unwrap_or(0);
    u8::try_from(scaled).unwrap_or(u8::MAX)
}

/// Feeds every sample of the raster, in order, as its raw value (not yet scaled), to `push`:
/// streamed, so no buffer of samples is held (M3 measurement: a `Vec<u32>` of them cost 12 bytes
/// a pixel).
fn samples(
    data: &[u8],
    h: &Header,
    count: usize,
    push: &mut dyn FnMut(u32),
) -> Result<(), FormatError> {
    let fed = std::cell::Cell::new(0usize);
    let mut out = |v: u32| {
        push(v);
        fed.set(fed.get().saturating_add(1));
    };
    if h.ascii {
        let mut t = Tokens { data, pos: h.data_at };
        while fed.get() < count {
            if matches!(h.kind, Kind::Bits { .. }) {
                // P1 digits need no separators: each 0 or 1 is one sample.
                t.skip_space_and_comments();
                match data.get(t.pos) {
                    Some(b'0') => out(0),
                    Some(b'1') => out(1),
                    Some(_) => return Err(BAD),
                    None => return Err(FormatError::Truncated),
                }
                t.pos = t.pos.saturating_add(1);
            } else {
                out(t.number()?);
            }
        }
        return Ok(());
    }
    let raster = data.get(h.data_at..).ok_or(FormatError::Truncated)?;
    if matches!(h.kind, Kind::Bits { .. }) {
        // P4: rows of packed bits, each row padded to a whole byte, most significant bit first.
        let width = usize::try_from(h.size.width()).map_err(|_e| BAD)?;
        let row_bytes = width.div_ceil(8);
        for row in raster.chunks(row_bytes.max(1)) {
            for x in 0..width {
                if fed.get() >= count {
                    break;
                }
                let byte = row.get(x / 8).ok_or(FormatError::Truncated)?;
                out(u32::from((byte >> 7usize.saturating_sub(x % 8)) & 1));
            }
        }
    } else if wide(h.maxval) == 1 {
        raster.iter().take(count).for_each(|&b| out(u32::from(b)));
    } else {
        let pairs = raster.as_chunks::<2>().0.iter().take(count);
        pairs.for_each(|&p| out(u32::from(u16::from_be_bytes(p))));
    }
    if fed.get() < count {
        return Err(FormatError::Truncated);
    }
    Ok(())
}

/// Decodes a PNM or PAM file, its work charged to `meter` before it is done.
///
/// # Errors
/// [`FormatError`] for a malformed, truncated or too costly file.
pub fn decode_metered(
    data: &[u8],
    limits: Limits,
    meter: &mut Meter,
) -> Result<Raster, FormatError> {
    let h = header(data)?;
    limits.check(h.size)?;
    let colours: usize = if h.kind == Kind::Rgb { 3 } else { 1 };
    let depth = colours.saturating_add(usize::from(h.alpha));
    let pixels = usize::try_from(h.size.pixels()).map_err(|_e| BAD)?;
    let count = pixels.checked_mul(depth).ok_or(BAD)?;
    let channels = if h.alpha { Channels::Rgba } else { Channels::Rgb };
    // The data must hold every sample before a buffer is made for them: a byte a sample at
    // least in ASCII, packed bits in P4, one or two bytes in binary.
    let rest = data.get(h.data_at..).unwrap_or_default();
    let need = if h.ascii {
        Some(count)
    } else if matches!(h.kind, Kind::Bits { .. }) {
        usize::try_from(h.size.width())
            .ok()
            .map(|w| w.div_ceil(8))
            .and_then(|row| row.checked_mul(usize::try_from(h.size.height()).ok()?))
    } else {
        count.checked_mul(wide(h.maxval))
    };
    if need.is_none_or(|n| n > rest.len()) {
        return Err(FormatError::Truncated);
    }
    meter.charge(units(pixels, PIXEL_WORK).saturating_add(units(data.len(), BYTE_WORK)))?;
    let mut out = reserved(pixels.saturating_mul(channels.count()), h.size)?;
    let (mut px, mut filled) = ([0u32; 4], 0usize);
    samples(data, &h, count, &mut |v| {
        if let Some(slot) = px.get_mut(filled) {
            *slot = v;
        }
        filled = filled.saturating_add(1);
        if filled < depth {
            return;
        }
        filled = 0;
        let [r, g, b] = match h.kind {
            Kind::Bits { one_is_black: true } => {
                let v = if px[0] == 1 { 0 } else { 255 };
                [v, v, v]
            }
            Kind::Bits { one_is_black: false } | Kind::Grey => {
                let v = scale(px[0], h.maxval);
                [v, v, v]
            }
            Kind::Rgb => [scale(px[0], h.maxval), scale(px[1], h.maxval), scale(px[2], h.maxval)],
        };
        out.extend_from_slice(&[r, g, b]);
        if h.alpha {
            out.push(scale(px.get(colours).copied().unwrap_or(0), h.maxval));
        }
    })?;
    Raster::new(h.size, channels, out)
}

impl Format for Pnm {
    fn name(&self) -> &'static str {
        "pnm"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &[
            "image/x-portable-anymap",
            "image/x-portable-bitmap",
            "image/x-portable-graymap",
            "image/x-portable-pixmap",
            "image/x-portable-arbitrarymap",
        ]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_pnm)
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let h = header(data)?;
        limits.check(h.size)?;
        Ok(ImageInfo { stored: h.size, orientation: Orientation::Identity, icc: None })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        let raster = decode_metered(data, limits, &mut Meter::new(limits))?;
        if raster.size != info.stored {
            return Err(FormatError::Corrupt("the PNM header changed between probe and decode"));
        }
        Ok(raster)
    }
}

#[cfg(test)]
mod tests {
    use super::Pnm;
    use cartouche_format::{Channels, Format, FormatError, Limits};

    fn decode(data: &[u8]) -> Result<(Channels, Vec<u8>), FormatError> {
        let info = Pnm.probe(data, Limits::default())?;
        Pnm.decode(data, &info, info.stored, Limits::default()).map(|r| (r.channels, r.pixels))
    }

    #[test]
    fn a_maxval_of_256_takes_two_bytes_a_sample() {
        // 256 of 256 is white; read as one byte a sample it would be 1 of 256, then 0.
        let (_, px) = decode(b"P5\n2 1\n256\n\x01\x00\x00\x80").unwrap();
        assert_eq!(px, [255, 255, 255, 128, 128, 128]);
        assert_eq!(decode(b"P5\n2 1\n256\n\x01\x00"), Err(FormatError::Truncated));
    }

    #[test]
    fn ascii_and_binary_bitmaps_have_one_as_black() {
        assert_eq!(decode(b"P1\n# c\n3 1\n101").unwrap().1, [0, 0, 0, 255, 255, 255, 0, 0, 0]);
        // P4, 10 wide: two bytes a row; 0b1000_0000 0b0100_0000 -> x=0 and x=9 black.
        let (_, px) = decode(b"P4 10 1\n\x80\x40").unwrap();
        assert_eq!(
            px.chunks(3).map(|p| p[0]).collect::<Vec<_>>(),
            [0, 255, 255, 255, 255, 255, 255, 255, 255, 0]
        );
    }

    #[test]
    fn grey_and_colour_scale_to_eight_bits() {
        assert_eq!(decode(b"P2 2 1 4\n0 4").unwrap().1, [0, 0, 0, 255, 255, 255]);
        assert_eq!(decode(b"P3 1 1 255 1 2 3").unwrap().1, [1, 2, 3]);
        assert_eq!(decode(b"P5 1 1 255\n\x80").unwrap().1, [128, 128, 128]);
        // 16-bit: 0x8000 of 65535 is 128.
        assert_eq!(decode(b"P6 1 1 65535\n\x80\x00\xff\xff\x00\x00").unwrap().1, [128, 255, 0]);
        // maxval 2: 1 of 2 rounds to 128.
        assert_eq!(decode(b"P5 1 1 2\n\x01").unwrap().1, [128, 128, 128]);
    }

    #[test]
    fn pam_with_alpha() {
        let pam = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n\x01\x02\x03\x80";
        assert_eq!(decode(pam).unwrap(), (Channels::Rgba, vec![1, 2, 3, 128]));
        let ga = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 2\nMAXVAL 255\nTUPLTYPE GRAYSCALE_ALPHA\nENDHDR\n\x10\x20";
        assert_eq!(decode(ga).unwrap(), (Channels::Rgba, vec![16, 16, 16, 32]));
    }

    #[test]
    fn every_standard_pam_tuple_type() {
        // BLACKANDWHITE types have MAXVAL 1 (Netpbm's PAM specification).
        let pam = |tuple: &str, depth: u8, body: &[u8]| {
            let maxval = if tuple.starts_with("BLACKANDWHITE") { 1 } else { 255 };
            let mut v = format!(
                "P7\nWIDTH 1\nHEIGHT 1\nDEPTH {depth}\nMAXVAL {maxval}\nTUPLTYPE {tuple}\nENDHDR\n"
            )
            .into_bytes();
            v.extend_from_slice(body);
            decode(&v).unwrap()
        };
        assert_eq!(
            pam("BLACKANDWHITE", 1, &[1]),
            (Channels::Rgb, vec![255, 255, 255]),
            "1 is white in PAM"
        );
        assert_eq!(pam("BLACKANDWHITE_ALPHA", 2, &[0, 1]), (Channels::Rgba, vec![0, 0, 0, 255]));
        assert_eq!(pam("GRAYSCALE", 1, &[9]), (Channels::Rgb, vec![9, 9, 9]));
        assert_eq!(pam("RGB", 3, &[1, 2, 3]), (Channels::Rgb, vec![1, 2, 3]));
    }

    #[test]
    fn short_or_bad_files_are_errors() {
        assert_eq!(decode(b"P6 2 2 255\n\x01\x02"), Err(FormatError::Truncated));
        assert_eq!(decode(b"P2 2 1 255\n7"), Err(FormatError::Truncated));
        assert!(decode(b"P5 1 1 0\n\x00").is_err());
        assert!(decode(b"P5 1 1 70000\n\x00").is_err());
        assert!(decode(b"P5 99999999999 1 255\n").is_err());
        assert!(
            decode(b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nTUPLTYPE CMYK\nENDHDR\n").is_err()
        );
        assert!(!Pnm.magic().matches(b"P8 1 1"));
        assert!(!Pnm.magic().matches(b"PK\x03\x04"));
        assert!(Pnm.magic().matches(b"P6\n"));
    }
}
