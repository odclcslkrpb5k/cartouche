//! A minimal reader for the core X requests the oracle judges, from a RECORD data stream: the
//! client's own bytes, little-endian (the viewer runs on the same machine as the server).

/// One request the oracle cares about, in the order the client sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    CreateWindow {
        window: u32,
        parent: u32,
        back_pixel: bool,
        back_pixmap: Option<u32>,
    },
    ChangeWindowAttributes {
        window: u32,
        back_pixel: bool,
        back_pixmap: Option<u32>,
    },
    MapWindow {
        window: u32,
    },
    UnmapWindow {
        window: u32,
    },
    ConfigureWindow {
        window: u32,
    },
    ChangeProperty {
        window: u32,
        property: u32,
        first_value: Option<u32>,
        /// For 8-bit text: a fingerprint of it without a ` — n/N` position (see `title_key`).
        title_key: Option<u64>,
    },
    DeleteProperty {
        window: u32,
        property: u32,
    },
    ClearArea {
        window: u32,
    },
    /// `PutImage`, `PolyFillRectangle`, `CopyArea` (as destination), or another drawing request.
    Draw {
        drawable: u32,
        opcode: u8,
    },
    /// An extension request (major opcode 128 and up): its minor opcode and its first word,
    /// which is the target drawable for the drawing requests the oracle judges.
    Extension {
        major: u8,
        minor: u8,
        first: u32,
    },
    Other {
        opcode: u8,
    },
}

const BACK_PIXMAP: u32 = 1 << 0;
const BACK_PIXEL: u32 = 1 << 1;

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let bytes: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    let bytes: [u8; 2] = b.get(at..at.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

/// Background settings from a window-attribute value list starting at `values`.
fn backgrounds(b: &[u8], mask: u32, values: usize) -> (bool, Option<u32>) {
    let pixmap = if mask & BACK_PIXMAP != 0 { u32_at(b, values) } else { None };
    (mask & BACK_PIXEL != 0, pixmap)
}

fn one(b: &[u8]) -> Request {
    let opcode = b.first().copied().unwrap_or(0);
    let at = |n| u32_at(b, n).unwrap_or(0);
    match opcode {
        1 => {
            let mask = at(28);
            let (back_pixel, back_pixmap) = backgrounds(b, mask, 32);
            Request::CreateWindow { window: at(4), parent: at(8), back_pixel, back_pixmap }
        }
        2 => {
            let mask = at(8);
            let (back_pixel, back_pixmap) = backgrounds(b, mask, 12);
            Request::ChangeWindowAttributes { window: at(4), back_pixel, back_pixmap }
        }
        8 => Request::MapWindow { window: at(4) },
        10 => Request::UnmapWindow { window: at(4) },
        12 => Request::ConfigureWindow { window: at(4) },
        18 => Request::ChangeProperty {
            window: at(4),
            property: at(8),
            first_value: u32_at(b, 24),
            title_key: (b.get(16) == Some(&8))
                .then(|| u32_at(b, 20))
                .flatten()
                .and_then(|n| b.get(24..24usize.saturating_add(usize::try_from(n).ok()?)))
                .map(title_key),
        },
        19 => Request::DeleteProperty { window: at(4), property: at(8) },
        61 => Request::ClearArea { window: at(4) },
        // CopyArea and CopyPlane name the destination second.
        62 | 63 => Request::Draw { drawable: at(8), opcode },
        // PolyPoint .. PolyFillArc, PutImage, ImageText, PolyText: the drawable comes first.
        64..=71 | 72 | 74..=77 => Request::Draw { drawable: at(4), opcode },
        128..=255 => Request::Extension {
            major: opcode,
            minor: b.get(1).copied().unwrap_or(0),
            first: at(4),
        },
        _ => Request::Other { opcode },
    }
}

/// Splits a RECORD `FromClient` data block into requests. A truncated tail is ignored.
#[must_use]
pub fn parse(data: &[u8]) -> Vec<Request> {
    let mut out = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let words = u16_at(rest, 2).unwrap_or(0);
        // BIG-REQUESTS: a zero length is followed by the 32-bit length, and the header grows.
        let (len, header) = if words == 0 {
            (u32_at(rest, 4).map_or(0, |w| usize::try_from(w).unwrap_or(0).saturating_mul(4)), 8)
        } else {
            (usize::from(words).saturating_mul(4), 4)
        };
        let Some(request) = rest.get(..len.max(4)) else { break };
        if header == 8 {
            // Drop the extra length word, so field offsets match the ordinary layout.
            let mut normal = request.get(..4).unwrap_or_default().to_vec();
            normal.extend_from_slice(request.get(8..).unwrap_or_default());
            out.push(one(&normal));
        } else {
            out.push(one(request));
        }
        rest = rest.get(len.max(4)..).unwrap_or_default();
    }
    out
}

/// A fingerprint of a title with its first ` — n/N` segment taken out: the position in the
/// folder, which the viewer adds once the background pass has counted the images (plan §4.8).
/// Two titles with the same key differ at most by that position.
#[must_use]
pub fn title_key(text: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    // WM_NAME is Latin-1, where the viewer writes the em dash as '?': both spellings alike.
    const SEP: &[u8] = b" ? ";
    let dash = "\u{2014}".as_bytes();
    let mut kept = Vec::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix(dash) {
            kept.push(b'?');
            rest = after;
        } else if let Some((first, after)) = rest.split_first() {
            kept.push(*first);
            rest = after;
        }
    }
    let mut from = 0;
    while let Some(at) = kept.get(from..).and_then(|t| t.windows(SEP.len()).position(|w| w == SEP))
    {
        let start = from.saturating_add(at);
        let body = start.saturating_add(SEP.len());
        let rest = kept.get(body..).unwrap_or_default();
        let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
        let a = digits(rest);
        let b = rest.get(a.saturating_add(1)..).map_or(0, digits);
        let end = body.saturating_add(a).saturating_add(1).saturating_add(b);
        let ends_segment = kept.get(end..).is_none_or(|t| t.is_empty() || t.starts_with(SEP));
        if a > 0 && b > 0 && rest.get(a) == Some(&b'/') && ends_segment {
            kept.drain(start..end);
            break;
        }
        from = body;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    kept.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::{Request, parse};

    fn words(ws: &[u32]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn create_window_with_a_background_pixel_is_seen() {
        // CreateWindow: opcode 1, length 9 words; wid 0x400001, parent 0x1e2, mask BackPixel.
        let mut b = words(&[
            0x0009_1801,
            0x0040_0001,
            0x0000_01e2,
            0,
            0x0001_0001,
            0x0001_0000,
            0x21,
            0x2,
            0x00ff_ffff,
        ]);
        b[0] = 1;
        assert_eq!(
            parse(&b),
            vec![Request::CreateWindow {
                window: 0x40_0001,
                parent: 0x1e2,
                back_pixel: true,
                back_pixmap: None
            }]
        );
    }

    #[test]
    fn a_stream_of_requests_is_split_by_length() {
        let mut map = words(&[0x0002_0008, 0x0040_0001]);
        map[0] = 8;
        let mut clear = words(&[0x0004_003d, 0x0040_0001, 0, 0]);
        clear[0] = 61;
        let mut both = map.clone();
        both.extend_from_slice(&clear);
        assert_eq!(
            parse(&both),
            vec![
                Request::MapWindow { window: 0x40_0001 },
                Request::ClearArea { window: 0x40_0001 }
            ]
        );
    }

    #[test]
    fn a_truncated_tail_is_ignored() {
        assert_eq!(parse(&[8, 0, 2, 0, 1]), vec![]);
    }
}
