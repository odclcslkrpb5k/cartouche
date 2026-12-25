//! AVIF (docs/plan.md §5; owner, 2026-12-24), still and animated, through paranoid-avif and paranoid-av1: our owner's
//! own decoders, no `unsafe`, their work metered, on up to four threads.
//!
//! The decoder has already cut, turned and mirrored the picture as the file says, so nothing is
//! left for an orientation. Colours come as sRGB, those brighter than white toned down, unless the
//! file has an ICC profile: then as stored, for the profile. Of a layered picture the sharpest layer
//! is shown, or the one the file asks for; where that cannot be read a smaller one is, marked as not
//! whole. The frames of an animation come composed in full; one stored smaller is drawn as large as the rest.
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
    Animation, Extent, Format, FormatError, Frame, ImageInfo, Limits, Magic, Orientation, Passes,
    Raster, Size, TOO_MUCH_WORK, clamp_delay, threads,
};
use paranoid_avif::Way;
use std::sync::Arc;

#[derive(Debug)]
pub struct Avif;

/// Our limits, in paranoid-avif's terms, work included.
fn their_limits(limits: Limits) -> paranoid_avif::Limits {
    paranoid_avif::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work,
    }
}

fn error(e: paranoid_avif::Error) -> FormatError {
    match e {
        paranoid_avif::Error::Truncated => FormatError::Truncated,
        paranoid_avif::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_avif::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_avif::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_avif::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_avif::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// Whether `head` begins with a file type box that names AVIF, as its own kind or among those it
/// is compatible with. HEIC, Canon's CR3 and films begin with such a box too.
fn looks_like_avif(head: &[u8]) -> bool {
    let Some((size, rest)) = head.split_first_chunk::<4>() else { return false };
    let Some(brands) = rest.strip_prefix(b"ftyp") else { return false };
    let inside = usize::try_from(u32::from_be_bytes(*size)).unwrap_or(0).saturating_sub(8);
    let brands = brands.get(..inside).unwrap_or(brands);
    let is_avif = |brand: &[u8; 4]| matches!(brand, b"avif" | b"avis");
    // Its own kind, that one's version, which is no brand, and those it is compatible with.
    match brands.as_chunks::<4>().0 {
        [own, _version, others @ ..] => is_avif(own) || others.iter().any(is_avif),
        [own] => is_avif(own),
        [] => false,
    }
}

/// A copy of the file's profile, whose size is the file's to say.
fn copied(profile: &[u8]) -> Result<Vec<u8>, FormatError> {
    let mut own = Vec::new();
    own.try_reserve_exact(profile.len())
        .map_err(|_e| FormatError::TooLarge { width: 0, height: 0 })?;
    own.extend_from_slice(profile);
    Ok(own)
}

/// Their picture as ours, marked if it is not whole.
fn raster(image: paranoid_avif::Image) -> Result<Raster, FormatError> {
    let size = image.raster.size();
    let count = image.raster.channels().count();
    let raster =
        Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
    // A sound file may have something left out: a layer over the limits, or what is not known here.
    if image.missing.damaged {
        raster.cut_short()
    } else if image.missing.is_nothing() {
        Ok(raster)
    } else {
        Ok(raster.left_out())
    }
}

/// Whether one size is the other made larger or smaller, but for a pixel lost to rounding: drawn in
/// the other's place, a picture of it is not distorted.
fn same_shape(one: Size, other: Size) -> bool {
    let across = u64::from(one.width()).saturating_mul(other.height().into());
    let down = u64::from(one.height()).saturating_mul(other.width().into());
    let pixel = u64::from(other.width()).saturating_add(other.height().into());
    across.abs_diff(down) < pixel
}

/// How large the picture is that `decode` gives.
fn picture(info: &paranoid_avif::Info) -> Result<Size, FormatError> {
    Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized AVIF"))
}

/// How large the file is shown: as its picture, or as its film where that begins with a frame stored
/// smaller than it is to be seen.
fn shown(info: &paranoid_avif::Info) -> Result<Size, FormatError> {
    let picture = picture(info)?;
    let film = info.film_size.and_then(|(width, height)| Size::new(width, height));
    let larger = film.filter(|film| {
        film.width() >= picture.width()
            && film.height() >= picture.height()
            && same_shape(picture, *film)
    });
    Ok(larger.unwrap_or(picture))
}

impl Format for Avif {
    fn name(&self) -> &'static str {
        "avif"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/avif"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_avif)
    }

    fn peak_bytes_a_pixel(&self, animated: bool) -> u8 {
        // Its samples are held in 16 bits, while tiles are read twice; most with transparency and
        // colours for each pixel. A film's frames are made in places of their own, and kept.
        if animated { 28 } else { 18 }
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_avif::probe(data, their_limits(limits)).map_err(error)?;
        let stored = shown(&info)?;
        limits.check(stored)?;
        let icc = paranoid_avif::profile(data, their_limits(limits)).map_err(error)?;
        Ok(ImageInfo {
            stored,
            orientation: Orientation::Identity,
            icc: icc.map(copied).transpose()?,
        })
    }

    fn decode(
        &self,
        data: &[u8],
        info: &ImageInfo,
        _hint: Size,
        limits: Limits,
    ) -> Result<Raster, FormatError> {
        limits.check(info.stored)?;
        let image = paranoid_avif::decode_metered_threads(
            data,
            Way::default(),
            their_limits(limits),
            &mut 0,
            threads(),
        )
        .map_err(error)?;
        let raster = raster(image)?;
        if raster.size == info.stored {
            return Ok(raster);
        }
        // Not whole, it may be a smaller layer than the one that was probed.
        let smaller = raster.extent != Extent::Whole
            && raster.size.width() <= info.stored.width()
            && raster.size.height() <= info.stored.height()
            && same_shape(raster.size, info.stored);
        // And a film may be shown larger than its first picture is stored.
        let probed = paranoid_avif::probe(data, their_limits(limits)).map_err(error)?;
        let of_a_film = raster.size == picture(&probed)? && shown(&probed)? == info.stored;
        if !smaller && !of_a_film {
            return Err(FormatError::Corrupt("the AVIF changed between probe and decode"));
        }
        Ok(raster)
    }

    fn animation(
        &self,
        data: Arc<[u8]>,
        info: &ImageInfo,
        limits: Limits,
    ) -> Result<Option<Box<dyn Animation>>, FormatError> {
        limits.check(info.stored)?;
        let theirs = their_limits(limits);
        let Some(plays) = paranoid_avif::probe(&data, theirs).map_err(error)?.plays else {
            return Ok(None);
        };
        let count = paranoid_avif::count(&data, theirs).map_err(error)?;
        if count < 2 {
            return Ok(None);
        }
        let passes = if plays == 0 { Passes::Forever } else { Passes::Times(plays) };
        // Each frame may take what one picture may, and a pass as much as all of them together.
        let max_work = theirs.max_work.saturating_mul(count.into());
        let pass = paranoid_avif::Limits { max_work, ..theirs };
        let film = AvifAnimation::new(data, info.stored, passes, pass, theirs.max_work)?;
        Ok(Some(Box::new(film)))
    }
}

/// An animated AVIF played.
struct AvifAnimation {
    data: Arc<[u8]>,
    /// What a pass may take, and the work each of its frames may.
    limits: paranoid_avif::Limits,
    each: u64,
    canvas: Size,
    passes: Passes,
    /// The frames of this pass.
    frames: paranoid_avif::Frames<Arc<[u8]>>,
    /// The first frame of the pass is still to come.
    first: bool,
    /// Why this pass stopped. (Asked again, the decoder would go on after what it could not read.)
    stopped: Option<FormatError>,
}

impl AvifAnimation {
    fn new(
        data: Arc<[u8]>,
        canvas: Size,
        passes: Passes,
        limits: paranoid_avif::Limits,
        each: u64,
    ) -> Result<Self, FormatError> {
        let frames = paranoid_avif::Frames::new(Arc::clone(&data), Way::default(), limits)
            .map_err(error)?
            .each_within(each)
            .on_threads(threads());
        Ok(Self { data, limits, each, canvas, passes, frames, first: true, stopped: None })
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
        let raster = raster(frame.image)?;
        // AV1 may store some frames smaller than others: they are drawn as large as the rest.
        if !same_shape(raster.size, self.canvas) {
            return Err(FormatError::Corrupt("an AVIF frame of another shape"));
        }
        Ok(Some(Frame { raster, delay_ms: clamp_delay(frame.duration) }))
    }
}

impl Animation for AvifAnimation {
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
    use super::{Avif, looks_like_avif, same_shape};
    use cartouche_format::{
        Extent, Format, FormatError, ImageInfo, Limits, Raster, Size, TOO_MUCH_WORK,
    };

    const PLAIN: &[u8] = include_bytes!("../../formats/tests/fixtures/avif/photo-420.avif");
    const LAYERED: &[u8] = include_bytes!("../../formats/tests/fixtures/avif/layered.avif");

    const HALF: &[u8] = include_bytes!("../../formats/tests/fixtures/avif/layered-half.avif");
    const FILM: &[u8] = include_bytes!("../../formats/tests/fixtures/anim/moving-avif.avif");
    const GROWING: &[u8] = include_bytes!("../../formats/tests/fixtures/anim/growing.avif");

    fn size(width: u32, height: u32) -> Size {
        Size::new(width, height).unwrap()
    }

    fn shown(data: &[u8]) -> Raster {
        let info = Avif.probe(data, Limits::default()).unwrap();
        Avif.decode(data, &info, info.stored, Limits::default()).unwrap()
    }

    #[test]
    fn only_a_file_that_names_avif_among_its_brands_is_one() {
        assert!(looks_like_avif(b"\0\0\0\x14ftypavif\0\0\0\0mif1rest"));
        assert!(looks_like_avif(b"\0\0\0\x18ftypmif1\0\0\0\0miafavifrest"), "compatible with it");
        assert!(looks_like_avif(b"\0\0\0\x14ftypavis\0\0\0\0avisrest"), "an animation");
        assert!(!looks_like_avif(b"\0\0\0\x18ftypheic\0\0\0\0mif1heicrest"));
        assert!(!looks_like_avif(b"\0\0\0\x18ftypcrx \0\0\0\x01crx isomrest"));
        assert!(!looks_like_avif(b"\0\0\0\x14ftypheicavifmif1rest"), "a version is no brand");
        assert!(!looks_like_avif(b"\0\0\0\x14ftypheic\0\0\0\0mif1avif"), "past the box");
        assert!(!looks_like_avif(b"") && !looks_like_avif(b"\0\0\0\x14ftyp"));
    }

    /// The frames of a pass until it ends, or why it stopped; the same if it is played again.
    fn play(data: &[u8], canvas: Size, limits: Limits) -> (Vec<Raster>, Option<FormatError>) {
        let info = ImageInfo { stored: canvas, ..Avif.probe(data, limits).unwrap() };
        let mut film = Avif.animation(data.into(), &info, limits).unwrap().expect("animated");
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
    fn a_layered_picture_is_shown_by_its_sharpest_layer_that_can_be_read() {
        assert_eq!(shown(PLAIN).extent, Extent::Whole);
        assert_eq!(shown(LAYERED).extent, Extent::Whole);
        let whole = shown(HALF);
        assert_eq!((whole.size, whole.extent), (size(64, 48), Extent::Whole));
        // Without the end of the last layer the one before it is shown, of half the size.
        let part = shown(&HALF[..HALF.len() - 8]);
        assert_eq!((part.size, part.extent), (size(32, 24), Extent::Damaged));
    }

    #[test]
    fn a_picture_with_something_not_known_about_it_says_so() {
        // What it is made of, which the file says has to be known, by a name that is not.
        let mut file = PLAIN.to_vec();
        let at = file.windows(4).position(|name| name == b"av1C").unwrap();
        file[at..at + 4].copy_from_slice(b"none");
        let (part, whole) = (shown(&file), shown(PLAIN));
        assert_eq!(part.extent, Extent::LeftOut);
        assert_eq!(part.pixels, whole.pixels);
    }

    #[test]
    fn a_picture_of_another_size_than_was_probed_is_refused() {
        let decode = |data: &[u8], w, h| {
            let info =
                ImageInfo { stored: size(w, h), ..Avif.probe(data, Limits::default()).unwrap() };
            Avif.decode(data, &info, info.stored, Limits::default()).map(|raster| raster.size)
        };
        let refused = Err(FormatError::Corrupt("the AVIF changed between probe and decode"));
        let part = &HALF[..HALF.len() - 8];
        for (w, h) in [(128, 96), (32, 24), (64, 47)] {
            assert_eq!(decode(HALF, w, h), refused, "whole, {w}x{h}");
        }
        assert_eq!(decode(part, 32, 24), Ok(size(32, 24)));
        for (w, h) in [(16, 12), (31, 24), (32, 23), (128, 48), (64, 96)] {
            assert_eq!(decode(part, w, h), refused, "in part, {w}x{h}");
        }
        // The first picture of a film, which is shown larger: as large as the film, and no other.
        assert_eq!(decode(GROWING, 64, 48), Ok(size(32, 24)));
        for (w, h) in [(128, 96), (64, 47), (16, 12)] {
            assert_eq!(decode(GROWING, w, h), refused, "a film, {w}x{h}");
        }
    }

    #[test]
    fn a_shape_is_the_same_but_for_a_pixel_lost_to_rounding() {
        assert!(same_shape(size(32, 24), size(64, 48)) && same_shape(size(64, 48), size(32, 24)));
        assert!(same_shape(size(33, 25), size(65, 49)), "halves, rounded up");
        assert!(!same_shape(size(48, 64), size(64, 48)), "turned");
        // From 64 and 48 together (112) on it is another: here by 96, and by 112 itself.
        assert!(same_shape(size(62, 48), size(64, 48)));
        assert!(!same_shape(size(61, 44), size(64, 48)) && !same_shape(size(61, 48), size(64, 48)));
    }

    #[test]
    fn a_film_cut_short_plays_its_whole_frames_and_then_says_why() {
        let canvas = size(64, 48);
        let (whole, end) = play(FILM, canvas, Limits::default());
        assert_eq!((whole.len(), end), (6, None));
        let (frames, end) = play(&FILM[..FILM.len() - 4], canvas, Limits::default());
        assert!(end.is_some());
        assert_eq!(frames, whole[..5]);
    }

    #[test]
    fn a_film_is_as_large_as_it_says_though_its_first_frame_is_stored_smaller() {
        let limits = Limits::default();
        let theirs = paranoid_avif::probe(GROWING, super::their_limits(limits)).unwrap();
        assert_eq!((theirs.width, theirs.height, theirs.film_size), (32, 24, Some((64, 48))));
        let info = Avif.probe(GROWING, limits).unwrap();
        assert_eq!(info.stored, size(64, 48));
        // Shown as a still, its picture is whole, and as large as it is stored.
        let still = shown(GROWING);
        assert_eq!((still.size, still.extent), (size(32, 24), Extent::Whole));
        // What a film says is only taken for its size if the first frame fits in it, undistorted.
        let says = |film_size| super::shown(&paranoid_avif::Info { film_size, ..theirs });
        for (film, wanted) in [
            (None, (32, 24)),
            (Some((32, 24)), (32, 24)),
            (Some((33, 25)), (33, 25)),
            (Some((65, 48)), (65, 48)),
            (Some((31, 24)), (32, 24)),
            (Some((32, 23)), (32, 24)),
            (Some((64, 24)), (32, 24)),
            (Some((0, 48)), (32, 24)),
        ] {
            assert_eq!(says(film), Ok(size(wanted.0, wanted.1)), "{film:?}");
        }
    }

    #[test]
    fn frames_stored_in_another_size_are_played_and_of_another_shape_are_not() {
        let sizes = |canvas| {
            let (frames, end) = play(GROWING, canvas, Limits::default());
            (frames.iter().map(|frame| frame.size).collect::<Vec<_>>(), end)
        };
        let all = vec![size(32, 24), size(64, 48), size(64, 48)];
        assert_eq!(sizes(size(32, 24)), (all.clone(), None));
        assert_eq!(sizes(size(64, 48)), (all, None));
        let other = Some(FormatError::Corrupt("an AVIF frame of another shape"));
        assert_eq!(sizes(size(48, 64)), (Vec::new(), other));
    }

    #[test]
    fn two_frames_are_an_animation_and_one_is_not() {
        let mut seen = [0; 7];
        for len in 0..=FILM.len() {
            let cut = &FILM[..len];
            let Ok(count) = paranoid_avif::count(cut, super::their_limits(Limits::default()))
            else {
                continue;
            };
            let Ok(info) = Avif.probe(cut, Limits::default()) else { continue };
            let film = Avif.animation(cut.into(), &info, Limits::default()).unwrap();
            assert_eq!(film.is_some(), count >= 2, "{count} frames, cut at {len}");
            seen[usize::try_from(count).unwrap()] += 1;
        }
        assert!(seen[1] > 0 && seen[2] > 0, "{seen:?}");
    }

    #[test]
    fn the_work_allowed_is_for_each_frame_and_not_for_the_film() {
        // What the frame that takes the most takes, and all six.
        let theirs = super::their_limits(Limits::default());
        let mut film = paranoid_avif::Frames::new(FILM, super::Way::default(), theirs).unwrap();
        let (mut before, mut most) = (film.spent(), 0);
        while film.next_frame().unwrap().is_some() {
            most = most.max(film.spent() - before);
            before = film.spent();
        }
        let within = |max_work| play(FILM, size(64, 48), Limits { max_work, ..Limits::default() });
        assert!(film.spent() > most * 3 / 2);
        assert_eq!(within(most * 3 / 2).0.len(), 6);
        // But no frame may take more, though there is as much left for the film.
        let (frames, end) = within(most - 1);
        assert!(frames.len() < 6);
        assert_eq!(end, Some(TOO_MUCH_WORK));
    }

    #[test]
    fn the_profile_in_the_file_is_given_whole() {
        let file = include_bytes!("../../formats/tests/fixtures/avif/profile.avif");
        let icc = Avif.probe(file, Limits::default()).unwrap().icc.unwrap();
        assert_eq!(icc.get(36..40), Some(&b"acsp"[..]), "a profile's own mark");
        let says = icc.first_chunk::<4>().map(|&size| u32::from_be_bytes(size));
        assert_eq!(says, u32::try_from(icc.len()).ok(), "as long as it says it is");
        assert_eq!(Avif.probe(PLAIN, Limits::default()).unwrap().icc, None);
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        assert_eq!(shown(&PLAIN[..PLAIN.len() * 3 / 4]).extent, Extent::Damaged);
    }
}
