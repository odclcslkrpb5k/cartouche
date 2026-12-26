//! An animation being drawn, frame by frame (docs/plan.md §5). No format here can be read backwards,
//! so an earlier frame is one still held, or is reached again from the first.

use cartouche_format::{Animation, FormatError, Frame, Passes};
use std::collections::VecDeque;

/// The memory for frames already drawn. A step back to one of them reads nothing; the frame before
/// them all is read from the first again, which fills this anew, so that the steps after it are free
/// too. Ten frames of 4K without alpha, forty of 1080p.
pub(crate) const HELD_BYTES: usize = 256 << 20;
const _: () = assert!(HELD_BYTES / (3840 * 2160 * 3) == 10);

pub(crate) struct Animated {
    anim: Box<dyn Animation>,
    /// The last frames `anim` gave, one after the other: the last of them is the one before `next`.
    held: VecDeque<Frame>,
    /// Their bytes, and the most they may be. (The last frame is held whatever its size.)
    bytes: usize,
    most: usize,
    /// The index in the pass of the frame `anim` gives next.
    next: u32,
    /// The frames in a pass, once one has ended.
    count: Option<u32>,
}

/// What a held frame counts for: small ones are more than their pixels.
fn bytes_of(frame: &Frame) -> usize {
    frame.raster.pixels.len().saturating_add(size_of::<Frame>())
}

impl Animated {
    pub(crate) fn new(anim: Box<dyn Animation>, most: usize) -> Self {
        Self { anim, held: VecDeque::new(), bytes: 0, most, next: 0, count: None }
    }

    /// Whether no frame has been drawn yet, or none since it began again.
    pub(crate) fn at_the_start(&self) -> bool {
        self.held.is_empty()
    }

    /// Where frame `n` is among those held.
    fn place(&self, n: u32) -> Option<usize> {
        let back = usize::try_from(self.next.checked_sub(n)?).ok()?;
        self.held.len().checked_sub(back).filter(|at| *at < self.held.len())
    }

    fn hold(&mut self, frame: Frame) {
        self.bytes = self.bytes.saturating_add(bytes_of(&frame));
        self.held.push_back(frame);
        self.next = self.next.saturating_add(1);
        while self.bytes > self.most && self.held.len() > 1 {
            let gone = self.held.pop_front().as_ref().map_or(0, bytes_of);
            self.bytes = self.bytes.saturating_sub(gone);
        }
    }

    fn restart(&mut self) -> Result<(), FormatError> {
        self.anim.restart()?;
        self.held.clear();
        self.bytes = 0;
        self.next = 0;
        Ok(())
    }

    /// Frame `n` of the pass, wrapping past its end: one that is held, or read on from the last of
    /// them, or from the first again when it was before them all.
    /// Also gives the frames in a pass (once known) and the passes in all (0: forever).
    pub(crate) fn frame(&mut self, n: u32) -> Result<(u32, Option<u32>, u32, &Frame), FormatError> {
        let mut want = match self.count {
            Some(count) => n.checked_rem(count).unwrap_or(0),
            None => n,
        };
        let at = loop {
            if let Some(at) = self.place(want) {
                break at;
            }
            if want < self.next {
                self.restart()?;
            } else if let Some(frame) = self.anim.next_frame()? {
                self.hold(frame);
            } else {
                // The pass ended before `want`: the count is known now; wrap.
                let count = self.next;
                if count == 0 {
                    return Err(FormatError::Corrupt("an animation with no frames"));
                }
                self.count = Some(count);
                want = want.checked_rem(count).unwrap_or(0);
            }
        };
        let passes = match self.anim.passes() {
            Passes::Forever => 0,
            Passes::Times(n) => n.max(1),
        };
        let frame = self.held.get(at).ok_or(FormatError::Corrupt("an animation frame"))?;
        Ok((want, self.count, passes, frame))
    }
}

#[cfg(test)]
mod tests {
    use super::{Animated, bytes_of};
    use cartouche_format::{Animation, Channels, FormatError, Frame, Passes, Raster, Size};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A film of `count` frames, each of its own colour, that counts how many were read.
    struct Film {
        count: u8,
        next: u8,
        read: Arc<AtomicU32>,
    }

    fn picture(n: u8) -> Frame {
        let size = Size::new(8, 8).unwrap();
        let raster = Raster::new(size, Channels::Rgb, vec![n; 8 * 8 * 3]).unwrap();
        Frame { raster, delay_ms: 40 }
    }

    impl Animation for Film {
        fn next_frame(&mut self) -> Result<Option<Frame>, FormatError> {
            if self.next == self.count {
                return Ok(None);
            }
            self.read.fetch_add(1, Ordering::Relaxed);
            self.next += 1;
            Ok(Some(picture(self.next - 1)))
        }
        fn restart(&mut self) -> Result<(), FormatError> {
            self.next = 0;
            Ok(())
        }
        fn passes(&self) -> Passes {
            Passes::Forever
        }
    }

    /// A film of ten frames of which `held` are held, and what says how many frames asking for one read.
    fn film(held: usize) -> impl FnMut(u32, u32) -> u32 {
        let read = Arc::new(AtomicU32::new(0));
        let anim = Box::new(Film { count: 10, next: 0, read: Arc::clone(&read) });
        let mut own = Animated::new(anim, held * bytes_of(&picture(0)));
        move |n, is| {
            let (index, _, passes, frame) = own.frame(n).unwrap();
            assert_eq!((index, passes), (is, 0), "asked for {n}");
            assert_eq!(*frame, picture(u8::try_from(is).unwrap()), "asked for {n}");
            assert!(own.held.len() <= held.max(1), "{} frames are held", own.held.len());
            assert_eq!(own.bytes, own.held.iter().map(bytes_of).sum::<usize>());
            read.swap(0, Ordering::Relaxed)
        }
    }

    #[test]
    fn steps_back_read_nothing_while_the_frames_are_held() {
        assert!(bytes_of(&picture(0)) > 8 * 8 * 3, "a frame counts for its pixels and more");
        let mut read = film(4);
        assert_eq!(read(7, 7), 8, "on to the eighth");
        assert_eq!([read(6, 6), read(5, 5), read(4, 4)], [0; 3], "the three before it are held");
        assert_eq!(read(4, 4), 0, "the same again, as a zoom asks");
        assert_eq!(read(3, 3), 4, "before them all: from the first");
        assert_eq!([read(2, 2), read(1, 1), read(0, 0)], [0; 3], "which holds those before it");
        assert_eq!([read(3, 3), read(4, 4)], [0, 1], "forwards, on from the last held");
    }

    #[test]
    fn a_film_held_whole_is_read_once() {
        let mut read = film(10);
        assert_eq!((0..10).map(|n| read(n, n)).sum::<u32>(), 10);
        assert_eq!([read(10, 0), read(1, 1), read(9, 9), read(10, 0)], [0; 4]);
    }

    #[test]
    fn a_longer_film_begins_again_at_its_end() {
        let mut read = film(4);
        assert_eq!(read(9, 9), 10);
        assert_eq!(read(10, 0), 1, "the first, read again");
        assert_eq!(read(9, 9), 9, "back from the first to the last");
        assert_eq!(read(8, 8), 0);
    }

    #[test]
    fn one_frame_is_held_however_large() {
        let mut read = film(0);
        assert_eq!([read(2, 2), read(2, 2), read(1, 1), read(2, 2)], [3, 0, 2, 1]);
    }

    #[test]
    fn a_film_of_no_frames_is_an_error() {
        let anim = Box::new(Film { count: 0, next: 0, read: Arc::default() });
        assert!(Animated::new(anim, 0).frame(0).is_err());
    }
}
