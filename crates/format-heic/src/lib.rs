//! HEIC, still and animated, as phones make it (docs/plan.md §5, §11; owner, 2026-12-25), through paranoid-heic and
//! paranoid-hevc: our owner's own decoders, no `unsafe`, their work metered, on up to
//! four threads.
//!
//! HEVC is under patents in many countries. So the registry has this format only with its `heic` feature,
//! which is off by default: without it no HEVC is built into the viewer.
//!
//! The decoder has already cut, turned and mirrored the picture as the file says, so nothing is
//! left for an orientation. Colours come as sRGB, those brighter than white toned down, unless the
//! file has an ICC profile: then as stored, for the profile. The frames of an animation come composed in
//! full, in the order in which they are shown.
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
    Size, TOO_MUCH_WORK, clamp_delay, names_brand, same_shape, shown_size, threads,
};
use paranoid_heic::Way;
use std::sync::Arc;

#[derive(Debug)]
pub struct Heic;

/// Our limits, in paranoid-heic's terms. Twice the work, as its own default: a phone's photo of 200 MP takes 1.4 times what
/// others may (14 s on four threads, 2026-12-25), and the helper's deadline holds as for all.
fn their_limits(limits: Limits) -> paranoid_heic::Limits {
    paranoid_heic::Limits {
        max_side: limits.max_side,
        max_pixels: limits.max_pixels,
        max_work: limits.max_work.saturating_mul(2),
    }
}

fn error(e: paranoid_heic::Error) -> FormatError {
    match e {
        paranoid_heic::Error::Truncated => FormatError::Truncated,
        paranoid_heic::Error::Unsupported(what) => FormatError::Unsupported(what),
        paranoid_heic::Error::Corrupt(what) => FormatError::Corrupt(what),
        paranoid_heic::Error::TooLarge { width, height } => FormatError::TooLarge { width, height },
        paranoid_heic::Error::WorkLimit => TOO_MUCH_WORK,
        paranoid_heic::Error::OutOfMemory => FormatError::TooLarge { width: 0, height: 0 },
    }
}

/// The brands of files with HEVC pictures (ISO/IEC 23008-12, annex B): stills, and then those that move, which
/// may have a still too.
const BRANDS: &[[u8; 4]] =
    &[*b"heic", *b"heix", *b"heim", *b"heis", *b"hevc", *b"hevx", *b"hevm", *b"hevs"];

/// The box of an HEVC picture's settings.
const SETTINGS: &[u8] = b"hvcC";
/// Where they are looked for: as much of a file as is read to list a folder.
const HEAD: usize = 4096;

/// By its brands; or it is of some still, it does not say which (`mif1` alone, as libheif names one of pictures
/// laid over each other), and has the settings of an HEVC picture.
fn looks_like_heic(head: &[u8]) -> bool {
    names_brand(head, BRANDS)
        || names_brand(head, &[*b"mif1"])
            && !names_brand(head, &[*b"avif"])
            && head.get(..HEAD).unwrap_or(head).windows(SETTINGS.len()).any(|own| own == SETTINGS)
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
fn raster(image: paranoid_heic::Image) -> Result<Raster, FormatError> {
    let size = image.raster.size();
    let count = image.raster.channels().count();
    let raster =
        Raster::from_samples(size.width(), size.height(), count, image.raster.into_samples())?;
    // A sound file may have something left out: what is not known here.
    if image.missing.damaged {
        raster.cut_short()
    } else if image.missing.is_nothing() {
        Ok(raster)
    } else {
        Ok(raster.left_out())
    }
}

/// How large the picture is that `decode` gives.
fn picture(info: &paranoid_heic::Info) -> Result<Size, FormatError> {
    Size::new(info.width, info.height).ok_or(FormatError::Corrupt("zero-sized HEIC"))
}

/// How large the file is shown: as its picture, or as its film where that is larger.
fn shown(info: &paranoid_heic::Info) -> Result<Size, FormatError> {
    Ok(shown_size(picture(info)?, info.film_size))
}

impl Format for Heic {
    fn name(&self) -> &'static str {
        "heic"
    }

    fn mime_types(&self) -> &'static [&'static str] {
        &["image/heic", "image/heif"]
    }

    fn magic(&self) -> Magic {
        Magic::Content(looks_like_heic)
    }

    fn peak_bytes_a_pixel(&self, _animated: bool) -> u8 {
        // Its samples are held in 16 bits; most with transparency and colours for each pixel: 18, the first frame of a
        // film too, and 22 for two such pictures laid over each other, on more threads than one.
        22
    }

    fn probe(&self, data: &[u8], limits: Limits) -> Result<ImageInfo, FormatError> {
        let info = paranoid_heic::probe(data, their_limits(limits)).map_err(error)?;
        let stored = shown(&info)?;
        limits.check(stored)?;
        let icc = paranoid_heic::profile(data, their_limits(limits)).map_err(error)?;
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
        let image = paranoid_heic::decode_metered_threads(
            data,
            Way::default(),
            their_limits(limits),
            &mut 0,
            threads(),
        )
        .map_err(error)?;
        let raster = raster(image)?;
        // (A film may be shown larger than its picture is stored.)
        if raster.size != info.stored {
            let probed = paranoid_heic::probe(data, their_limits(limits)).map_err(error)?;
            if raster.size != picture(&probed)? || shown(&probed)? != info.stored {
                return Err(FormatError::Corrupt("the HEIC changed between probe and decode"));
            }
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
        let Some(plays) = paranoid_heic::probe(&data, theirs).map_err(error)?.plays else {
            return Ok(None);
        };
        let count = paranoid_heic::count(&data, theirs).map_err(error)?;
        if count < 2 {
            return Ok(None);
        }
        let passes = if plays == 0 { Passes::Forever } else { Passes::Times(plays) };
        // Each frame may take what one picture may, and a pass as much as all of them together.
        let max_work = theirs.max_work.saturating_mul(count.into());
        let pass = paranoid_heic::Limits { max_work, ..theirs };
        let film = HeicAnimation::new(data, info.stored, passes, pass, theirs.max_work)?;
        Ok(Some(Box::new(film)))
    }
}

/// An animated HEIC played.
struct HeicAnimation {
    data: Arc<[u8]>,
    /// What a pass may take, and the work each of its frames may.
    limits: paranoid_heic::Limits,
    each: u64,
    canvas: Size,
    passes: Passes,
    /// The frames of this pass.
    frames: paranoid_heic::Frames<Arc<[u8]>>,
    /// The first frame of the pass is still to come.
    first: bool,
    /// Why this pass stopped. (Asked again, the decoder would go on after what it could not read.)
    stopped: Option<FormatError>,
}

impl HeicAnimation {
    fn new(
        data: Arc<[u8]>,
        canvas: Size,
        passes: Passes,
        limits: paranoid_heic::Limits,
        each: u64,
    ) -> Result<Self, FormatError> {
        let frames = paranoid_heic::Frames::new(Arc::clone(&data), Way::default(), limits)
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
        // Frames may be stored in more sizes than one: they are drawn as large as the rest.
        if !same_shape(raster.size, self.canvas) {
            return Err(FormatError::Corrupt("a HEIC frame of another shape"));
        }
        Ok(Some(Frame { raster, delay_ms: clamp_delay(frame.duration) }))
    }
}

impl Animation for HeicAnimation {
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
    use super::{Heic, HeicAnimation, looks_like_heic};
    use cartouche_format::{
        Extent, Format, FormatError, ImageInfo, Limits, Passes, Raster, Size, TOO_MUCH_WORK,
    };

    const PLAIN: &[u8] = include_bytes!("../../formats/tests/fixtures/heic/photo-420.heic");
    const GRID: &[u8] = include_bytes!("../../formats/tests/fixtures/heic/grid.heic");
    /// Six frames, stored in another order than they are shown in.
    const FILM: &[u8] = include_bytes!("../../formats/tests/fixtures/anim/moving-heic.heic");

    fn size(width: u32, height: u32) -> Size {
        Size::new(width, height).unwrap()
    }

    /// The film, which says that it is to be shown in another size.
    fn film_said_to_be(width: u16, height: u16) -> Vec<u8> {
        let mut file = FILM.to_vec();
        let at = file.windows(4).position(|name| name == b"tkhd").unwrap();
        // (The box from its name on, in the version with times of 32 bits. It ends with the two sizes, each of
        // 16 bits before the point and 16 after it.)
        let head = file.split_at_mut(at).1.first_chunk_mut::<88>().unwrap();
        let [_, _, _, _, 0, .., w0, w1, _, _, h0, h1, _, _] = head else { panic!("version 1") };
        ([*w0, *w1], [*h0, *h1]) = (width.to_be_bytes(), height.to_be_bytes());
        file
    }

    /// The frames of a pass until it ends, or why it stopped; the same if it is played again.
    fn play(data: &[u8], canvas: Size, limits: Limits) -> (Vec<Raster>, Option<FormatError>) {
        let info = ImageInfo { stored: canvas, ..Heic.probe(data, limits).unwrap() };
        let mut film = Heic.animation(data.into(), &info, limits).unwrap().expect("animated");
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

    fn shown(data: &[u8]) -> Raster {
        let info = Heic.probe(data, Limits::default()).unwrap();
        Heic.decode(data, &info, info.stored, Limits::default()).unwrap()
    }

    #[test]
    fn only_a_file_that_names_a_brand_of_hevc_pictures_is_one() {
        assert!(looks_like_heic(b"\0\0\0\x18ftypheic\0\0\0\0mif1heicrest"), "a phone's");
        assert!(looks_like_heic(b"\0\0\0\x18ftypmif1\0\0\0\0mif1heixrest"), "compatible with it");
        assert!(looks_like_heic(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevcrest"), "one that moves");
        assert!(!looks_like_heic(b"\0\0\0\x18ftypavif\0\0\0\0mif1miafrest"));
        assert!(
            !looks_like_heic(b"\0\0\0\x14ftypmif1\0\0\0\0mif1rest"),
            "of what, it does not say"
        );
        assert!(looks_like_heic(b"\0\0\0\x14ftypmif1\0\0\0\0mif1..hvcC"), "its settings do");
        assert!(!looks_like_heic(b"\0\0\0\x18ftypavif\0\0\0\0mif1avif..hvcC"), "another's");
        assert!(!looks_like_heic(b"\0\0\0\x14ftypisom\0\0\0\0isom..hvcC"), "a film");
        assert!(!looks_like_heic(b"\0\0\0\x18ftypcrx \0\0\0\x01crx isomrest"));
        assert!(!looks_like_heic(b""));
    }

    #[test]
    fn settings_are_looked_for_where_a_folder_is_read_and_no_further() {
        let with = |before: usize| {
            let mut head = b"\0\0\0\x14ftypmif1\0\0\0\0mif1".to_vec();
            head.resize(before, 0);
            head.extend_from_slice(b"hvcC");
            looks_like_heic(&head)
        };
        assert!(with(4092) && !with(4093));
    }

    #[test]
    fn the_profile_in_the_file_is_given_whole() {
        let file = include_bytes!("../../formats/tests/fixtures/heic/profile.heic");
        let icc = Heic.probe(file, Limits::default()).unwrap().icc.unwrap();
        assert_eq!(icc.get(36..40), Some(&b"acsp"[..]), "a profile's own mark");
        let says = icc.first_chunk::<4>().map(|&size| u32::from_be_bytes(size));
        assert_eq!(says, u32::try_from(icc.len()).ok(), "as long as it says it is");
        assert_eq!(Heic.probe(PLAIN, Limits::default()).unwrap().icc, None);
    }

    #[test]
    fn one_cut_short_is_marked_as_damaged() {
        assert_eq!((shown(PLAIN).extent, shown(GRID).extent), (Extent::Whole, Extent::Whole));
        let part = shown(&GRID[..GRID.len() * 3 / 4]);
        assert_eq!((part.size, part.extent), (shown(GRID).size, Extent::Damaged));
        assert_ne!(part.pixels, shown(GRID).pixels);
    }

    #[test]
    fn pictures_laid_over_each_other_are_shown_whole() {
        let layers = shown(include_bytes!("../../formats/tests/fixtures/heic/layers.heic"));
        assert_eq!((layers.size, layers.extent), (Size::new(90, 60).unwrap(), Extent::Whole));
    }

    #[test]
    fn a_picture_with_something_not_known_about_it_says_so() {
        // Its settings, which the file says have to be known, by a name that is not.
        let mut file = PLAIN.to_vec();
        let at = file.windows(4).position(|name| name == b"pixi").unwrap();
        file[at..at + 4].copy_from_slice(b"none");
        // (That it has to be known is the first bit where the property is given to the picture.)
        let owners = file.windows(4).position(|name| name == b"ipma").unwrap();
        for v in &mut file[owners + 15..owners + 15 + usize::from(PLAIN[owners + 14])] {
            *v |= 0x80;
        }
        let part = shown(&file);
        assert_eq!(part.extent, Extent::LeftOut);
        assert_eq!(part.pixels, shown(PLAIN).pixels);
    }

    #[test]
    fn a_picture_may_take_twice_the_work_of_others_and_no_more() {
        let mut spent = 0;
        let theirs = super::their_limits(Limits::default());
        paranoid_heic::decode_metered(PLAIN, super::Way::default(), theirs, &mut spent).unwrap();
        let info = Heic.probe(PLAIN, Limits::default()).unwrap();
        let within = |max_work| {
            let limits = Limits { max_work, ..Limits::default() };
            Heic.decode(PLAIN, &info, info.stored, limits).err()
        };
        assert_eq!(within(spent.div_ceil(2)), None);
        assert_eq!(within(spent.div_ceil(2) - 1), Some(TOO_MUCH_WORK));
    }

    #[test]
    fn a_picture_of_another_size_than_was_probed_is_refused() {
        let info = Heic.probe(PLAIN, Limits::default()).unwrap();
        let other = ImageInfo { stored: Size::new(64, 47).unwrap(), ..info };
        assert_eq!(
            Heic.decode(PLAIN, &other, other.stored, Limits::default()).err(),
            Some(FormatError::Corrupt("the HEIC changed between probe and decode"))
        );
    }

    #[test]
    fn a_film_cut_short_plays_its_whole_frames_and_then_says_why() {
        let canvas = size(96, 64);
        let (whole, end) = play(FILM, canvas, Limits::default());
        assert_eq!((whole.len(), end), (6, None));
        // (The frame that is stored last is not the one that is shown last.)
        let (frames, end) = play(&FILM[..FILM.len() - 4], canvas, Limits::default());
        assert!(end.is_some() && !frames.is_empty() && frames.len() < 6, "{}", frames.len());
        assert_eq!(frames, whole[..frames.len()]);
    }

    #[test]
    fn a_film_is_as_large_as_it_says_though_its_frames_are_stored_smaller() {
        let limits = Limits::default();
        let file = film_said_to_be(192, 128);
        let info = Heic.probe(&file, limits).unwrap();
        assert_eq!(info.stored, size(192, 128));
        // Shown as a still, its picture is whole, and as large as it is stored.
        let still = shown(&file);
        assert_eq!((still.size, still.extent), (size(96, 64), Extent::Whole));
        assert_eq!(play(&file, info.stored, limits), play(FILM, size(96, 64), limits));
        // Of another shape it is not believed; and no other size is what was probed.
        assert_eq!(Heic.probe(&film_said_to_be(192, 64), limits).unwrap().stored, size(96, 64));
        for (width, height) in [(96, 64), (192, 127), (48, 32)] {
            let other = ImageInfo { stored: size(width, height), ..info.clone() };
            assert_eq!(
                Heic.decode(&file, &other, other.stored, limits).err(),
                (other.stored != still.size)
                    .then_some(FormatError::Corrupt("the HEIC changed between probe and decode")),
                "{width}x{height}"
            );
        }
    }

    #[test]
    fn frames_of_another_shape_are_not_played() {
        let other = Some(FormatError::Corrupt("a HEIC frame of another shape"));
        assert_eq!(play(FILM, size(64, 96), Limits::default()), (Vec::new(), other));
    }

    #[test]
    fn a_film_is_read_on_as_many_threads_as_a_still() {
        // (Were it not, no picture would tell: only how long it takes.)
        let limits = super::their_limits(Limits::default());
        let film = HeicAnimation::new(FILM.into(), size(96, 64), Passes::Forever, limits, 1);
        let says = format!("{:?}", film.unwrap().frames);
        assert!(says.contains(&format!("threads: {}", super::threads())), "{says}");
    }

    #[test]
    fn two_frames_are_an_animation_and_one_is_not() {
        let mut seen = [0; 7];
        for len in 0..=FILM.len() {
            let cut = &FILM[..len];
            let Ok(count) = paranoid_heic::count(cut, super::their_limits(Limits::default()))
            else {
                continue;
            };
            let Ok(info) = Heic.probe(cut, Limits::default()) else { continue };
            let film = Heic.animation(cut.into(), &info, Limits::default()).unwrap();
            assert_eq!(film.is_some(), count >= 2, "{count} frames, cut at {len}");
            seen[usize::try_from(count).unwrap()] += 1;
        }
        assert!(seen[1] > 0 && seen[2] > 0, "{seen:?}");
    }

    #[test]
    fn the_work_allowed_is_for_each_frame_and_not_for_the_film() {
        // What the frame that takes the most takes, and all six.
        let theirs = super::their_limits(Limits::default());
        let mut film = paranoid_heic::Frames::new(FILM, super::Way::default(), theirs).unwrap();
        let (mut before, mut most) = (film.spent(), 0);
        while film.next_frame().unwrap().is_some() {
            most = most.max(film.spent() - before);
            before = film.spent();
        }
        // (Each may take twice what is allowed here.)
        let within = |work: u64| {
            play(FILM, size(96, 64), Limits { max_work: work / 2, ..Limits::default() })
        };
        assert!(film.spent() > most * 3 / 2);
        assert_eq!(within(most * 3 / 2).0.len(), 6);
        // But no frame may take more, though there is as much left for the film.
        let (frames, end) = within(most - 1);
        assert!(frames.len() < 6);
        assert_eq!(end, Some(TOO_MUCH_WORK));
    }
}
