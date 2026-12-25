//! The format interface (docs/plan.md §5): what every image format crate implements, and what it
//! hands the pipeline.

use crate::{Orientation, Size};
use std::fmt;

/// How a format is recognised from the first bytes of a file. Never by extension, except for a
/// format with no magic at all (docs/plan.md §5). Not comparable: two content checks are equal
/// only by what they accept, which a function pointer cannot say.
#[derive(Clone, Copy, Debug)]
pub enum Magic {
    /// The file starts with these bytes, and no other format's file does.
    Strong(&'static [u8]),
    /// No unique signature, but the head can be validated (PNM's `P1`..`P7`, BMP's header,
    /// ICO's directory): tried after every strong magic.
    Content(fn(&[u8]) -> bool),
    /// No signature at all (TGA): accepted only when the file's extension is one of these and
    /// the head validates (docs/plan.md §5). Tried last.
    Extension(&'static [&'static str], fn(&[u8]) -> bool),
}

impl Magic {
    /// Whether `head` is this format's, by content alone; an [`Magic::Extension`] format never
    /// matches by content.
    #[must_use]
    pub fn matches(self, head: &[u8]) -> bool {
        match self {
            Self::Strong(bytes) => head.starts_with(bytes),
            Self::Content(check) => check(head),
            Self::Extension(..) => false,
        }
    }

    /// Whether `head` is this format's given the file's `extension` (lower case, no dot).
    #[must_use]
    pub fn matches_named(self, head: &[u8], extension: Option<&str>) -> bool {
        match self {
            Self::Extension(extensions, check) => {
                extension.is_some_and(|e| extensions.contains(&e)) && check(head)
            }
            Self::Strong(_) | Self::Content(_) => self.matches(head),
        }
    }

    /// How sure a match is: strong magic first, then content checks, then extensions.
    #[must_use]
    pub fn rank(self) -> u8 {
        match self {
            Self::Strong(_) => 0,
            Self::Content(_) => 1,
            Self::Extension(..) => 2,
        }
    }
}

/// Whether `head` begins with a file type box (ISO/IEC 14496-12) that names one of `brands`, as its own
/// kind or among those it is compatible with. AVIF, HEIC, Canon's CR3 and films all begin with such a box.
#[must_use]
pub fn names_brand(head: &[u8], brands: &[[u8; 4]]) -> bool {
    let Some((size, rest)) = head.split_first_chunk::<4>() else { return false };
    let Some(named) = rest.strip_prefix(b"ftyp") else { return false };
    let inside = usize::try_from(u32::from_be_bytes(*size)).unwrap_or(0).saturating_sub(8);
    let named = named.get(..inside).unwrap_or(named);
    // Its own kind, that one's version, which is no brand, and those it is compatible with.
    match named.as_chunks::<4>().0 {
        [own, _version, others @ ..] => {
            brands.contains(own) || others.iter().any(|other| brands.contains(other))
        }
        [own] => brands.contains(own),
        [] => false,
    }
}

/// Caps applied before anything is allocated (BD-1): a decompression bomb is refused at `probe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_side: u32,
    pub max_pixels: u64,
    /// The largest file read at all (docs/plan.md §5): checked against its size before reading.
    pub max_bytes: u64,
    /// The most work one decode may do, in units of about a nanosecond, charged before it is done
    /// (BD-10): every decoder meters its own.
    pub max_work: u64,
}

impl Default for Limits {
    /// 65 535 per side (JPEG's own limit), 200 MP (an RGBA raster of 800 MB at worst), files of
    /// up to 512 MiB, and 2^34 units of work (about 17 seconds, inside the helper's deadline; the
    /// paranoid-codecs decoders' own default).
    fn default() -> Self {
        Self { max_side: 65_535, max_pixels: 200_000_000, max_bytes: 512 << 20, max_work: 1 << 34 }
    }
}

impl Limits {
    /// # Errors
    /// [`FormatError::TooLarge`] when `size` exceeds a cap.
    pub fn check(self, size: Size) -> Result<(), FormatError> {
        if size.width() > self.max_side
            || size.height() > self.max_side
            || size.pixels() > self.max_pixels
        {
            return Err(FormatError::TooLarge { width: size.width(), height: size.height() });
        }
        Ok(())
    }
}

/// What `probe` learns from headers alone, without decoding pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    /// The raster as stored, before orientation.
    pub stored: Size,
    /// From EXIF (or the container's own field), already parsed; `Identity` when absent.
    pub orientation: Orientation,
    /// The embedded ICC profile, reassembled; `None` means sRGB is assumed (docs/plan.md §4.3).
    pub icc: Option<Vec<u8>>,
}

impl ImageInfo {
    /// The size as it shows on screen.
    #[must_use]
    pub fn display_size(&self) -> Size {
        self.orientation.display_size(self.stored)
    }
}

/// The channel layout of a decoded raster: 8 bits per channel, straight (not premultiplied)
/// alpha. Formats convert grey, palettes and 16-bit to these (16-bit precision is M3's concern).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channels {
    Rgb,
    Rgba,
}

impl Channels {
    #[must_use]
    pub fn count(self) -> usize {
        match self {
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }
}

/// How much of its image a [`Raster`] shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    Whole,
    /// The readable part of a damaged file: what could not be read is whatever the format's decoder
    /// leaves there (grey, black or transparent). See [`Raster::cut_short`].
    Damaged,
    /// A drawing without something it asks for: a linked file (none is ever opened), a character no
    /// font here has, more work than is allowed. The file itself may be sound.
    LeftOut,
    /// A picture the file carries of itself, all of it: a camera's in its raw file (not what the
    /// sensor saw, developed), or Photoshop's thumbnail in a file saved with nothing larger.
    Preview,
}

/// Decoded pixels in stored axes, possibly at a reduced size (a JPEG decoded at 1/2, 1/4, 1/8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raster {
    pub size: Size,
    pub channels: Channels,
    pub pixels: Vec<u8>,
    pub extent: Extent,
    /// Whether its colours are near and not right: inks made light without their profile. The title
    /// says so (owner, 2026-12-24).
    pub approximate: bool,
}

impl Raster {
    /// # Errors
    /// [`FormatError::Corrupt`] if `pixels` is not exactly `size` × the channel count.
    pub fn new(size: Size, channels: Channels, pixels: Vec<u8>) -> Result<Self, FormatError> {
        let want =
            usize::try_from(size.pixels()).ok().and_then(|p| p.checked_mul(channels.count()));
        if want != Some(pixels.len()) {
            return Err(FormatError::Corrupt("the decoder returned the wrong number of bytes"));
        }
        Ok(Self { size, channels, pixels, extent: Extent::Whole, approximate: false })
    }

    /// A decoder's 8-bit samples, `count` a pixel, as RGB or RGBA: grey is widened, with its alpha
    /// if it has one; the others are kept as they are.
    ///
    /// # Errors
    /// [`FormatError`] if there is no such image, or `samples` is not exactly one.
    pub fn from_samples(
        width: u32,
        height: u32,
        count: usize,
        samples: Vec<u8>,
    ) -> Result<Self, FormatError> {
        let size = Size::new(width, height).ok_or(FormatError::Corrupt("a zero-sized image"))?;
        let (channels, pixels) = match count {
            3 => (Channels::Rgb, samples),
            4 => (Channels::Rgba, samples),
            1 => (Channels::Rgb, samples.iter().flat_map(|&l| [l, l, l]).collect()),
            2 => (
                Channels::Rgba,
                samples.as_chunks::<2>().0.iter().flat_map(|&[l, a]| [l, l, l, a]).collect(),
            ),
            _ => return Err(FormatError::Unsupported("a layout of more than four samples")),
        };
        Self::new(size, channels, pixels)
    }

    /// Four inks a pixel (cyan, magenta, yellow, black; 255 is full cover) as the light they leave,
    /// with no profile, as browsers do without one: (255 - ink) x (255 - black) / 255. So its
    /// colours are approximate, and marked so.
    ///
    /// # Errors
    /// [`FormatError::Corrupt`] if `inks` is not exactly four for each pixel.
    pub fn from_inks(size: Size, inks: &[u8]) -> Result<Self, FormatError> {
        let (pixels, rest) = inks.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(FormatError::Corrupt("the decoder returned the wrong number of bytes"));
        }
        let light = |ink: u8, black: u8| {
            let v = u32::from(!ink).saturating_mul(u32::from(!black)) / 255;
            u8::try_from(v).unwrap_or(u8::MAX)
        };
        let rgb = pixels.iter().flat_map(|&[c, m, y, k]| [light(c, k), light(m, k), light(y, k)]);
        Self::new(size, Channels::Rgb, rgb.collect()).map(Self::with_approximate_colours)
    }

    /// This raster as one whose colours are near and not right ([`Raster::approximate`]).
    #[must_use]
    pub fn with_approximate_colours(mut self) -> Self {
        self.approximate = true;
        self
    }

    /// This raster as the readable part of a damaged file (owner, 2026-12-21: half a picture is
    /// better than none). One with nothing in it, every pixel the same, is still an error: a
    /// blank window would say less than the reason does.
    ///
    /// # Errors
    /// [`FormatError::Truncated`] if every pixel is the same.
    pub fn cut_short(mut self) -> Result<Self, FormatError> {
        let mut pixels = self.pixels.chunks_exact(self.channels.count());
        let first = pixels.next();
        if pixels.all(|p| Some(p) == first) {
            return Err(FormatError::Truncated);
        }
        self.extent = Extent::Damaged;
        Ok(self)
    }

    /// This raster as a drawing with something left out ([`Extent::LeftOut`]). Never an error, even
    /// with nothing in it: the file may be sound, and empty but for what is missing.
    #[must_use]
    pub fn left_out(mut self) -> Self {
        self.extent = Extent::LeftOut;
        self
    }

    /// This raster as the preview a file carries of itself ([`Extent::Preview`]); a damaged one stays so.
    #[must_use]
    pub fn preview(mut self) -> Self {
        if self.extent == Extent::Whole {
            self.extent = Extent::Preview;
        }
        self
    }
}

/// Why a file could not be shown. Kinds and fixed texts only, never file contents or paths
/// (DP-3): the message reaches the title and stderr.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// The file ends before the image does.
    Truncated,
    /// A valid file this decoder does not handle (an arithmetic-coded JPEG, an exotic PNG...).
    Unsupported(&'static str),
    /// Larger than [`Limits`] allow.
    TooLarge { width: u32, height: u32 },
    /// The bytes are not a valid image of this format.
    Corrupt(&'static str),
}

/// What a decode that would pass [`Limits::max_work`] reports, before any of that work is done.
pub const TOO_MUCH_WORK: FormatError =
    FormatError::Corrupt("an image that takes too much work to decode");

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the file is truncated"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::TooLarge { width, height } => write!(f, "too large ({width}×{height})"),
            Self::Corrupt(what) => write!(f, "corrupt: {what}"),
        }
    }
}

impl std::error::Error for FormatError {}

/// One image format (docs/plan.md §5). A new format is a crate implementing this, one line in
/// the `formats` registry, and a fixtures directory.
pub trait Format: Send + Sync + fmt::Debug {
    /// A short name for messages and tests ("png").
    fn name(&self) -> &'static str;
    /// The MIME types the desktop file lists.
    fn mime_types(&self) -> &'static [&'static str];
    fn magic(&self) -> Magic;
    /// The most memory a decode takes, in bytes a pixel of the image, its raster included: what
    /// `formats/tests/peak.rs` holds the decoder to. The viewer budgets neighbours by it. The default
    /// is the largest of the older formats' ceilings (progressive JPEG's). Of an animation it is what the
    /// first frame takes, which is all that is drawn of a neighbour.
    fn peak_bytes_a_pixel(&self, _animated: bool) -> u8 {
        9
    }
    /// Headers only: size, orientation, colour profile. Checks `limits` before returning.
    ///
    /// # Errors
    /// Why the file cannot be shown.
    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError>;
    /// The pixels, decoded at `hint` (stored axes) or the smallest size the format can produce
    /// at or above it; never smaller than `hint` unless the image itself is, or is not whole: of a
    /// picture stored in layers of growing size, a smaller one may be all that can be read.
    ///
    /// # Errors
    /// Why the file cannot be shown.
    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError>;

    /// The animation, if the file is one (docs/plan.md §5): frames composed in full on the
    /// canvas, which is `info.stored`. `None` for a still image, the default. The data is shared
    /// so the animation can outlive the call.
    ///
    /// # Errors
    /// Why the animation cannot be played.
    fn animation(
        &self,
        _data: std::sync::Arc<[u8]>,
        _info: &ImageInfo,
        _limits: Limits,
    ) -> Result<Option<Box<dyn crate::Animation>>, FormatError> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::{Channels, Extent, FormatError, Limits, Magic, Raster};
    use crate::Size;

    #[test]
    fn a_raster_cut_short_is_kept_unless_it_shows_nothing() {
        let size = Size::new(3, 1).unwrap();
        let of = |px: &[u8]| Raster::new(size, Channels::Rgb, px.to_vec()).unwrap();
        let part = of(&[1, 2, 3, 0, 0, 0, 0, 0, 0]);
        assert_eq!(part.extent, Extent::Whole, "unless said otherwise");
        let shown = part.clone().cut_short().unwrap();
        assert_eq!((shown.extent, &shown.pixels), (Extent::Damaged, &part.pixels));
        assert_eq!(of(&[128; 9]).cut_short(), Err(FormatError::Truncated), "all grey");
        let same = of(&[1, 2, 3, 1, 2, 3, 1, 2, 3]);
        assert_eq!(same.cut_short(), Err(FormatError::Truncated), "one colour, not one value");
    }

    #[test]
    fn samples_become_rgb_or_rgba() {
        let of = |count, samples: &[u8]| {
            Raster::from_samples(1, 1, count, samples.to_vec()).map(|r| (r.channels, r.pixels))
        };
        assert_eq!(of(1, &[7]), Ok((Channels::Rgb, vec![7, 7, 7])));
        assert_eq!(of(2, &[7, 9]), Ok((Channels::Rgba, vec![7, 7, 7, 9])));
        assert_eq!(of(3, &[1, 2, 3]), Ok((Channels::Rgb, vec![1, 2, 3])));
        assert_eq!(of(4, &[1, 2, 3, 4]), Ok((Channels::Rgba, vec![1, 2, 3, 4])));
        assert!(of(5, &[0; 5]).is_err() && of(0, &[]).is_err());
        assert!(of(3, &[0; 4]).is_err(), "not exactly one image");
        assert!(Raster::from_samples(0, 1, 3, Vec::new()).is_err());
    }

    #[test]
    fn limits_accept_exactly_their_caps_and_refuse_one_more() {
        let l = Limits { max_side: 100, max_pixels: 5000, max_bytes: 0, max_work: 0 };
        let s = |w, h| Size::new(w, h).unwrap();
        assert_eq!(l.check(s(100, 50)), Ok(()), "side and pixels exactly at the caps");
        assert_eq!(l.check(s(50, 100)), Ok(()));
        assert!(l.check(s(101, 1)).is_err());
        assert!(l.check(s(1, 101)).is_err());
        assert!(l.check(s(100, 51)).is_err(), "5100 pixels");
        assert!(l.check(s(51, 99)).is_err(), "5049 pixels");
    }

    #[test]
    fn errors_say_what_happened() {
        assert_eq!(FormatError::Truncated.to_string(), "the file is truncated");
        assert_eq!(
            FormatError::Unsupported("lossless JPEG").to_string(),
            "unsupported: lossless JPEG"
        );
        assert_eq!(FormatError::TooLarge { width: 3, height: 4 }.to_string(), "too large (3×4)");
        assert_eq!(FormatError::Corrupt("bad").to_string(), "corrupt: bad");
    }

    #[test]
    fn limits_refuse_bombs() {
        let l = Limits::default();
        assert!(l.check(Size::new(6000, 4000).unwrap()).is_ok());
        assert!(l.check(Size::new(65_536, 1).unwrap()).is_err());
        assert!(l.check(Size::new(20_000, 20_000).unwrap()).is_err());
    }

    #[test]
    fn magic_matches_prefixes_only() {
        let png = Magic::Strong(b"\x89PNG\r\n\x1a\n");
        assert!(png.matches(b"\x89PNG\r\n\x1a\n...."));
        assert!(!png.matches(b"\x89PNG"));
        assert!(!png.matches(b"GIF89a"));
    }

    #[test]
    fn a_raster_must_hold_exactly_its_pixels() {
        let s = Size::new(2, 2).unwrap();
        assert!(Raster::new(s, Channels::Rgb, vec![0; 12]).is_ok());
        assert_eq!(
            Raster::new(s, Channels::Rgba, vec![0; 12]),
            Err(FormatError::Corrupt("the decoder returned the wrong number of bytes"))
        );
    }

    #[test]
    fn inks_become_the_light_they_leave_and_are_marked_approximate() {
        use super::Raster;
        // No ink is white, full black is black whatever the rest, and half of each multiplies.
        let inks = [0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 55, 0, 55, 55, 55, 155];
        let raster = Raster::from_inks(Size::new(2, 2).unwrap(), &inks).unwrap();
        assert_eq!(raster.pixels, [255, 255, 255, 0, 0, 0, 0, 255, 200, 78, 78, 78]);
        assert!(raster.approximate);
        for wrong in [&inks[..12], &inks[..15]] {
            assert!(Raster::from_inks(Size::new(2, 2).unwrap(), wrong).is_err());
        }
    }
}
