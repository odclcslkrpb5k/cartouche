//! JPEG XL (docs/plan.md §5; owner, 2026-12-24), still and animated, through paranoid-jxl: our
//! owner's own decoder, no `unsafe`, its work metered.
//!
//! The decoder has already turned the picture as the file says, so nothing is left for an
//! orientation. Colours come as sRGB, those brighter than white toned down, unless the file has an
//! ICC profile for them: then as stored, for the profile. Inks (CMYK) come as sRGB without their
//! profile, and are marked approximate. A lossy picture is decoded at a half, a quarter or an eighth
//! where that covers what is wanted, in less time. The frames of an animation come composed in full.
//!
//! Reads outside data, so it carries the no-panic lint block (docs/plan.md §7).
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
    Animation, Format, FormatError, Frame, ImageInfo, Limits, Magic, Orientation, Passes, Raster,
    Size, TOO_MUCH_WORK, clamp_delay,
};
use paranoid_jxl::Way;
use std::sync::Arc;

#[derive(Debug)]
pub struct Jxl;

/// Our limits, in paranoid-jxl's terms, work included.
fn their_limits(limits: Limits) -> paranoid_jxl::Limits {
    paranoid_jxl::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_jxl::Error) -> FormatError {
    match e {
        paranoid_jxl::Error::Truncated => FormatError::Truncated,
        paranoid_jxl::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_jxl::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_jxl::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_jxl::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_jxl::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The picture alone, or a file of boxes, whose first is always the same.
fn looks_like_jxl(head: &[u8]) -> bool {
    head.starts_with(b"\xff\x0a") || head.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n")
}

/// Their picture as ours, marked if it is not whole, or was stored as inks.
fn raster(image: paranoid_jxl::Image, inks: bool) -> Result<Raster, FormatError> {
    let size = image.raster.size();
    let count = image.raster.channels().count();
    let raster =
        Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
    let raster = if inks { raster.with_approximate_colours() } else { raster };
    if image.missing.damaged {
        raster.cut_short()
    } else if image.missing.is_nothing() {
        Ok(raster)
    } else {
        Ok(raster.left_out())
    }
}

impl Format for Jxl {
    fn name(&self) -> &'static str {
        "jxl"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/jxl"]
    }

    fn magic(&self) -> Magic {
        // Two beginnings, both the format's own.
        Magic::Content(looks_like_jxl)
    }

    fn peak_bytes_a_pixel(&self, _animated: bool) -> u8 {
        // Its samples are held as floats; most with transparency and noise.
        30
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_jxl::probe(data, their_limits(limits)).map_err(error)?;
        let stored =
            Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized JPEG XL"))?;
        limits.check(stored)?;
        let icc = paranoid_jxl::profile(data, their_limits(limits)).map_err(error)?;
        Ok(ImageInfo { stored, orientation: Orientation::Identity, icc })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let (width, height) = (info.stored.width(), info.stored.height());
        let least = (hint.width().min(width), hint.height().min(height));
        let wanted = (least != (width, height)).then_some(least);
        let image = paranoid_jxl::decode(data, wanted, their_limits(limits)).map_err(error)?;
        let size = image.raster.size();
        if !(least.0..=width).contains(&size.width())
            || !(least.1..=height).contains(&size.height())
        {
            return Err(FormatError::Corrupt("the JPEG XL changed between probe and decode"));
        }
        let inks = paranoid_jxl::probe(data, their_limits(limits)).map_err(error)?.inks;
        raster(image, inks)
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        let theirs = their_limits(limits);
        let Some(plays) = paranoid_jxl::probe(&data, theirs).map_err(error)?.plays else {
            return Ok(None);
        };
        let count = paranoid_jxl::count(&data, theirs).map_err(error)?;
        if count < 2 {
            return Ok(None);
        }
        let passes = if plays == 0 { Passes::Forever } else { Passes::Times(plays) };
        // Each frame may take what one picture may, and a pass as much as all of them together.
        let max_work = theirs.max_work.saturating_mul(count.into());
        let pass = paranoid_jxl::Limits { max_work, ..theirs };
        let film = JxlAnimation::new(data, info.stored, passes, pass, theirs.max_work)?;
        Ok(Some(Box::new(film)))
    }
}

/// An animated JPEG XL played.
struct JxlAnimation {
    data: Arc<[u8]>,
    /// What a pass may take, and the work each of its frames may.
    limits: paranoid_jxl::Limits,
    each: u64,
    canvas: Size,
    inks: bool,
    passes: Passes,
    /// The frames of this pass.
    frames: paranoid_jxl::Frames<Arc<[u8]>>,
    /// The first frame of the pass is still to come.
    first: bool,
    /// Why this pass stopped. (Asked again, the decoder would go on after what it could not read.)
    stopped: Option<FormatError>,
}

impl JxlAnimation {
    fn new(
        data: Arc<[u8]>,
        canvas: Size,
        passes: Passes,
        limits: paranoid_jxl::Limits,
        each: u64,
    ) -> Result<Self, FormatError> {
        let inks = paranoid_jxl::probe(&data, limits).map_err(error)?.inks;
        let frames = paranoid_jxl::Frames::new(Arc::clone(&data), Way::default(), limits)
            .map_err(error)?
            .each_within(each);
        Ok(Self { data, limits, each, canvas, inks, passes, frames, first: true, stopped: None })
    }

    fn read(&mut self) -> Result<Option<Frame>, FormatError> {
        let Some(frame) = self.frames.next_frame().map_err(error)? else {
            return Ok(None);
        };
        // The first frame is shown as far as it goes, as a still is; a later one in part ends the
        // animation before it.
        let first = std::mem::replace(&mut self.first, false);
        if !first && frame.image.missing.damaged {
            return Err(FormatError::Truncated);
        }
        let raster = raster(frame.image, self.inks)?;
        if raster.size != self.canvas {
            return Err(FormatError::Corrupt("a JPEG XL frame of another size"));
        }
        Ok(Some(Frame { raster, delay_ms: clamp_delay(frame.duration) }))
    }
}

impl Animation for JxlAnimation {
    fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
        if let Some(why) = &self.stopped {
            return Err(why.clone());
        }
        let own = self.read();
        self.stopped = own.as_ref().err().cloned();
        own
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        *self =
            Self::new(Arc::clone(&self.data), self.canvas, self.passes, self.limits, self.each)?;
        Ok(())
    }

    fn passes(&self) -> Passes {
        self.passes
    }
}

#[cfg(test)]
mod tests {
    use super::{Jxl, looks_like_jxl};
    use cartouche_format::{
        Extent, Format, FormatError, ImageInfo, Limits, Magic, Raster, Size, TOO_MUCH_WORK,
    };

    const LOSSY: &[u8] = include_bytes!("../../formats/tests/fixtures/jxl/lossy.jxl");
    const LARGER: &[u8] = include_bytes!("../../formats/tests/fixtures/jxl/progressive.jxl");
    const PROFILE: &[u8] = include_bytes!("../../formats/tests/fixtures/jxl/profile.jxl");
    const FILM: &[u8] = include_bytes!("../../formats/tests/fixtures/anim/compose-jxl.jxl");

    fn shown(data: &[u8], hint: Option<(u32, u32)>) -> Raster {
        let info = Jxl.probe(data, Limits::default()).unwrap();
        let hint = hint.map_or(info.stored, |(w, h)| Size::new(w, h).unwrap());
        Jxl.decode(data, &info, hint, Limits::default()).unwrap()
    }

    /// The frames of a pass until it ends, or why it stopped; the same if it is played again.
    fn play(data: &[u8], limits: Limits) -> (Vec<Raster>, Option<FormatError>) {
        let info = Jxl.probe(data, limits).unwrap();
        let mut film = Jxl.animation(data.into(), &info, limits).unwrap().expect("animated");
        let mut pass = || {
            let mut frames = Vec::new();
            let end = loop {
                match film.next_frame() {
                    Ok(Some(frame)) => frames.push(frame.raster),
                    Ok(None) => break None,
                    Err(why) => break Some(why),
                }
            };
            if end.is_some() {
                assert_eq!(film.next_frame().err(), end, "asked again, it is still stopped");
            }
            film.restart().unwrap();
            (frames, end)
        };
        let first = pass();
        assert_eq!(pass(), first, "a second pass is as the first");
        first
    }

    #[test]
    fn both_beginnings_are_known_and_nothing_less() {
        assert!(matches!(Jxl.magic(), Magic::Content(_)));
        assert!(looks_like_jxl(b"\xff\x0a\x01") && looks_like_jxl(b"\0\0\0\x0cJXL \r\n\x87\nrest"));
        assert!(!looks_like_jxl(b"\xff") && !looks_like_jxl(b"\xff\xd8\xff"));
        assert!(!looks_like_jxl(b"\0\0\0\x0cJXL ") && !looks_like_jxl(b"\0\0\0\x0cjP  \r\n\x87\n"));
    }

    #[test]
    fn the_smallest_size_that_covers_the_hint_is_decoded() {
        let size = |hint| {
            let size = shown(LARGER, Some(hint)).size;
            (size.width(), size.height())
        };
        assert_eq!(size((24, 16)), (24, 16));
        assert_eq!(size((25, 16)), (48, 32), "one column more");
        assert_eq!(size((24, 17)), (48, 32), "one row more");
        assert_eq!(size((49, 32)), (96, 64), "a half");
        assert_eq!(size((96, 65)), (192, 128), "more than a half");
        assert_eq!(size((9000, 9000)), (192, 128), "more than there is");
    }

    #[test]
    fn a_picture_of_another_size_than_was_probed_is_refused() {
        let info = Jxl.probe(LOSSY, Limits::default()).unwrap();
        for (w, h) in [(64, 40), (56, 48), (64, 56), (72, 48)] {
            let stored = Size::new(w, h).unwrap();
            let other = ImageInfo { stored, ..info.clone() };
            assert_eq!(
                Jxl.decode(LOSSY, &other, stored, Limits::default()).err(),
                Some(FormatError::Corrupt("the JPEG XL changed between probe and decode")),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn two_frames_are_an_animation_and_one_is_not() {
        let mut seen = [0; 5];
        for len in 0..=FILM.len() {
            let cut = &FILM[..len];
            let Ok(count) = paranoid_jxl::count(cut, super::their_limits(Limits::default())) else {
                continue;
            };
            let info = Jxl.probe(cut, Limits::default()).unwrap();
            let film = Jxl.animation(cut.into(), &info, Limits::default()).unwrap();
            assert_eq!(film.is_some(), count >= 2, "{count} frames, cut at {len}");
            seen[usize::try_from(count).unwrap()] += 1;
        }
        assert!(seen[1] > 0 && seen[2] > 0, "{seen:?}");
    }

    #[test]
    fn the_profile_in_the_file_is_given_whole() {
        let icc = Jxl.probe(PROFILE, Limits::default()).unwrap().icc.unwrap();
        assert_eq!(icc.get(36..40), Some(&b"acsp"[..]), "a profile's own mark");
        let says = icc.first_chunk::<4>().map(|&size| u32::from_be_bytes(size));
        assert_eq!(says, u32::try_from(icc.len()).ok(), "as long as it says it is");
        assert_eq!(Jxl.probe(LOSSY, Limits::default()).unwrap().icc, None);
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        assert_eq!(shown(LARGER, None).extent, Extent::Whole);
        assert_eq!(shown(&LARGER[..LARGER.len() * 3 / 4], None).extent, Extent::Damaged);
    }

    #[test]
    fn a_film_cut_short_plays_its_whole_frames_and_then_says_why() {
        let (whole, end) = play(FILM, Limits::default());
        assert_eq!((whole.len(), end), (4, None));
        let (frames, end) = play(&FILM[..FILM.len() - 4], Limits::default());
        assert!(end.is_some());
        assert_eq!(frames, whole[..3]);
    }

    #[test]
    fn the_work_allowed_is_for_each_frame_and_not_for_the_film() {
        // What the first frame takes, and all four.
        let theirs = super::their_limits(Limits::default());
        let mut film = paranoid_jxl::Frames::new(FILM, super::Way::default(), theirs).unwrap();
        let begun = film.spent();
        film.next_frame().unwrap().unwrap();
        let one = film.spent() - begun;
        while film.next_frame().unwrap().is_some() {}
        let within = |max_work| play(FILM, Limits { max_work, ..Limits::default() });
        assert!(film.spent() > one * 3 / 2);
        assert_eq!(within(one * 3 / 2).0.len(), 4);
        // But no frame may take more, though there is as much left for the film.
        assert_eq!(within(one - 1), (Vec::new(), Some(TOO_MUCH_WORK)));
    }

    #[test]
    fn inks_are_marked_approximate() {
        const INKS: &[u8] = include_bytes!("../../formats/tests/fixtures/jxl/inks.jxl");
        assert!(shown(INKS, None).approximate);
        assert!(!shown(LOSSY, None).approximate);
        assert!(play(FILM, Limits::default()).0.iter().all(|frame| !frame.approximate));
    }
}
